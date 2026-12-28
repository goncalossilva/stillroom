"""Analyze available photos offline: python -m worker.index."""

import fcntl
import hashlib
import json
import os
import sqlite3
import sys
from collections import Counter, defaultdict
from collections.abc import Generator
from contextlib import closing, contextmanager
from dataclasses import replace
from io import BytesIO
from itertools import chain
from pathlib import Path
from string import ascii_lowercase, ascii_uppercase
from typing import NamedTuple

import numpy as np
from PIL import Image

from .boxes import Box, box_iou, inside
from .cat_head import CatHeadFinder, small_head
from .dates import filename_date
from .inference import (
    BODY_MODEL,
    CAT_MODEL,
    FACE_NMS,
    FACE_ONLY_MODEL,
    PERSON_MODEL,
    VECTOR_DTYPE,
    Analyzer,
    Region,
    Vector,
    match_drawings,
    match_faces,
    theme_score,
)
from .library import connect
from .models import MODEL_DIR
from .subjects import Group, identity_groups, possible_merges

ASCII_LOWER = str.maketrans(ascii_uppercase, ascii_lowercase)
NAME_FLOORS = {PERSON_MODEL: 0.52, CAT_MODEL: 0.80}

REMOVE_REDUNDANT_BODIES = Path(__file__).with_name("remove_redundant_bodies.sql").read_text()
AUTOMATIC_CAT = "r.kind='cat' AND r.model=? AND r.id GLOB 'worker:*'"


def run(data: Path, *, model_dir: Path = MODEL_DIR) -> None:
    data = data.resolve(strict=True)
    with (data / "worker.lock").open("a") as lock, closing(connect(data)) as db:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        worker_tables(db)
        if not db.execute("SELECT 1 FROM photos WHERE available LIMIT 1").fetchone():
            return
        recover_dates(db)
        analysis = Analyzer(model_dir)
        refresh_cats(db, analysis)
        analyzed = analyze_photos(db, analysis)
        extend_regions(db, analysis)
        find_cat_heads(db, analysis)
        analysis.release_image_models()
        scored = score_themes(db, analysis)
        suggestions(db)
        cluster_subjects(db)
        print(json.dumps({"analyzed": analyzed, "scores_updated": scored}), flush=True)


def worker_tables(db: sqlite3.Connection) -> None:
    db.execute("""
        CREATE TABLE IF NOT EXISTS worker_theme_text(
          id INTEGER PRIMARY KEY REFERENCES themes(id) ON DELETE CASCADE,
          prompt TEXT NOT NULL, model TEXT NOT NULL, embedding BLOB NOT NULL)
    """)
    # Snapshot existing photos before analyzing new uploads. Empty queues record completion.
    snapshot_photos(
        db,
        "worker_date_recovery",
        "SELECT id FROM photos WHERE available AND captured_at IS NULL AND filename IS NOT NULL",
    )
    # Only drawings already present at upgrade can be retired. A photo may wait
    # in the queue while someone draws a new box or until it is included again.
    snapshot_photos(
        db,
        "worker_people_refresh",
        """SELECT p.id,(SELECT json_group_array(id) FROM regions WHERE photo_id=p.id
                           AND kind='person' AND model='manual')
           FROM photos p WHERE p.available AND p.model!=''""",
        extra_column="drawings TEXT NOT NULL",
    )
    # The full refresh already uses the current detector. Rescanning all
    # views also covers any unfinished quarter-turn retries.
    snapshot_photos(
        db,
        "worker_face_rescan",
        """SELECT id FROM photos WHERE available AND model!=''
           AND id NOT IN (SELECT photo_id FROM worker_people_refresh)""",
    )
    db.execute("DROP TABLE IF EXISTS worker_face_tilts")
    db.execute("DROP TABLE IF EXISTS worker_face_recovery")
    # The first RF-DETR upgrade only checked photos without cats. Carry over
    # unfinished misses, but don't scan the rest of the library again.
    if db.execute("SELECT 1 FROM sqlite_schema WHERE name='worker_cat_recovery'").fetchone():
        missing = "SELECT photo_id FROM worker_cat_recovery"
    else:
        missing = """SELECT p.id FROM photos p WHERE p.available AND p.model!=''
            AND NOT EXISTS(SELECT 1 FROM regions WHERE photo_id=p.id AND kind='cat')"""
    snapshot_photos(
        db,
        "worker_cat_refresh",
        f"{missing} UNION SELECT r.photo_id FROM regions r WHERE {AUTOMATIC_CAT}",
        (CAT_MODEL,),
    )
    db.execute("DROP TABLE IF EXISTS worker_cat_recovery")
    db.execute("DROP TABLE IF EXISTS worker_cat_cleanup")  # The detector now deduplicates directly.
    snapshot_photos(
        db,
        "worker_cat_faces",
        f"""SELECT DISTINCT r.photo_id FROM regions r WHERE {AUTOMATIC_CAT} AND EXISTS (
               SELECT 1 FROM regions f WHERE f.photo_id=r.photo_id AND f.model GLOB 'yunet*')""",
        (CAT_MODEL,),
    )
    # This includes interrupted photo retries. Previously skipped group photos
    # still have SQL NULL and enter the normal pass without a queue entry.
    snapshot_photos(
        db,
        "worker_cat_head_retry",
        f"""SELECT DISTINCT r.photo_id FROM regions r
            WHERE {AUTOMATIC_CAT} AND r.cat_head IS NOT NULL""",
        (CAT_MODEL,),
    )
    db.execute("DROP TABLE IF EXISTS worker_cat_tilt_retry")
    db.execute("DROP TABLE IF EXISTS worker_cat_thumbnail_retry")
    db.execute("DROP TABLE IF EXISTS worker_cat_head_recovery")


def snapshot_photos(
    db: sqlite3.Connection,
    table: str,
    query: str,
    params: tuple[str, ...] = (),
    *,
    extra_column: str | None = None,
) -> None:
    if db.execute("SELECT 1 FROM sqlite_schema WHERE name=?", (table,)).fetchone():
        return
    columns = "photo_id TEXT PRIMARY KEY REFERENCES photos(id) ON DELETE CASCADE"
    if extra_column:
        columns += f",{extra_column}"
    with write_snapshot(db):
        db.execute(f"CREATE TABLE {table}({columns})")
        db.execute(f"INSERT INTO {table} {query}", params)


def recover_dates(db: sqlite3.Connection) -> None:
    # Originals aren't retained. Use only the saved name, never a derivative's mtime.
    while batch := db.execute("""SELECT q.photo_id,p.filename FROM worker_date_recovery q
            JOIN photos p ON p.id=q.photo_id ORDER BY q.photo_id LIMIT 256""").fetchall():
        updates = [
            (*stamp, pid, name) for pid, name in batch if (stamp := filename_date(name)).value
        ]
        with db:
            # A concurrent reupload or deletion wins. Commit misses with the batch too.
            db.executemany(
                """UPDATE photos SET captured_at=?,date_source=?
                   WHERE id=? AND available AND captured_at IS NULL AND filename=?""",
                updates,
            )
            db.executemany(
                "DELETE FROM worker_date_recovery WHERE photo_id=?", ((pid,) for pid, _ in batch)
            )


def discard_region(db: sqlite3.Connection, rid: str) -> None:
    # Reviews belong to this region. Don't reject the name on a new detection.
    db.execute("DELETE FROM labels WHERE region_id=?", (rid,))
    db.execute("DELETE FROM rejections WHERE region_id=?", (rid,))
    invalidate_match(db, rid)
    db.execute("DELETE FROM regions WHERE id=?", (rid,))


def invalidate_match(db: sqlite3.Connection, rid: str) -> None:
    # Remove both sides of stale pairs even if the worker stops before regrouping.
    db.execute(
        """DELETE FROM subject_matches WHERE pair IN
           (SELECT pair FROM subject_matches WHERE region_id=?)""",
        (rid,),
    )


def refresh_cats(db: sqlite3.Connection, analysis: Analyzer) -> None:
    pending = """SELECT q.photo_id,p.source FROM worker_cat_refresh q
                 JOIN photos p ON p.id=q.photo_id
                 WHERE p.available AND NOT p.excluded AND p.model!=''"""
    last = ""
    invalidated = False
    while batch := db.execute(
        f"{pending} AND q.photo_id>? ORDER BY q.photo_id LIMIT 32", (last,)
    ).fetchall():
        last = batch[-1][0]
        for pid, source in batch:
            saved = saved_regions(db, pid)
            cats = [s for s in saved if s.region.kind == "cat"]
            removed: set[str] = set()
            added: list[Region] = []
            # A drawing may have filled a previously empty photo while it waited.
            if not cats or any(s.automatic_cat for s in cats):
                try:
                    jpeg = Path(source).read_bytes()
                except FileNotFoundError:
                    continue
                with Image.open(BytesIO(jpeg)) as image:
                    fresh = analysis.regions(image, cats_only=True)
                    removed, added = cat_changes(cats, fresh, image.size)
            with write_snapshot(db):
                if db.execute(f"{pending} AND q.photo_id=?", (pid,)).fetchone() != (pid, source):
                    continue
                if saved_regions(db, pid) != saved:
                    continue  # Retry after a concurrent drawing or review.
                if removed and not invalidated:
                    # Changed examples can affect other photos. Rebuild at the end of the run.
                    db.execute("""UPDATE regions SET suggested_name=NULL
                        WHERE kind='cat' AND suggested_name IS NOT NULL""")
                    db.execute("""UPDATE regions SET cluster_id=NULL
                        WHERE kind='cat' AND cluster_id GLOB 'auto:*'""")
                    db.execute("""DELETE FROM subject_matches WHERE region_id IN
                        (SELECT id FROM regions WHERE kind='cat')""")
                    invalidated = True
                for rid in removed:
                    discard_region(db, rid)
                for cat in added:
                    save_region(db, pid, cat)
                if added and any(s.region.model.startswith("yunet") for s in saved):
                    db.execute("INSERT OR IGNORE INTO worker_cat_faces VALUES(?)", (pid,))
                db.execute("DELETE FROM worker_cat_refresh WHERE photo_id=?", (pid,))


def analyze_photos(db: sqlite3.Connection, analysis: Analyzer) -> int:
    done = 0
    last = ""
    while True:
        batch = db.execute(
            """SELECT id,source,model FROM photos WHERE id>? AND available
               AND (embedding IS NULL OR model!=?) ORDER BY id LIMIT 32""",
            (last, analysis.version),
        ).fetchall()
        if not batch:
            return done
        last = batch[-1][0]
        for digest, source, previous_model in batch:
            try:
                # Use one snapshot for both models. A delete may unlink the source at any time.
                jpeg = Path(source).read_bytes()
            except FileNotFoundError:
                continue
            embedding = analysis.image_vector(jpeg).tobytes()
            # Detect only on first analysis. A theme refresh must preserve reviewed regions
            # and must not run a new detector even when no regions were found before.
            regions = None
            if not previous_model:
                with Image.open(BytesIO(jpeg)) as image:
                    regions = analysis.regions(image)
            with db:
                changed = db.execute(
                    """UPDATE photos SET embedding=?,model=?
                       WHERE id=? AND available AND source=? AND model=?""",
                    (embedding, analysis.version, digest, source, previous_model),
                ).rowcount
                if not changed:
                    continue  # The photo was deleted or its analysis was reset.
                if regions is not None:
                    replace_regions(db, digest, regions)
                    # A deleted photo with delivery history keeps its ID on reupload.
                    db.execute("DELETE FROM worker_people_refresh WHERE photo_id=?", (digest,))
                    db.execute("DELETE FROM worker_face_rescan WHERE photo_id=?", (digest,))
                    db.execute("DELETE FROM worker_cat_faces WHERE photo_id=?", (digest,))
                    db.execute("DELETE FROM worker_cat_refresh WHERE photo_id=?", (digest,))
                db.execute("DELETE FROM theme_scores WHERE photo_id=?", (digest,))
            done += 1


def extend_regions(db: sqlite3.Connection, analysis: Analyzer) -> None:
    # Share the source read and ownership check with any pending new drawings.
    pending = """SELECT p.id,p.source,q.drawings,f.photo_id IS NOT NULL,c.photo_id IS NOT NULL
                 FROM photos p LEFT JOIN worker_people_refresh q ON q.photo_id=p.id
                 LEFT JOIN worker_face_rescan f ON f.photo_id=p.id
                 LEFT JOIN worker_cat_faces c ON c.photo_id=p.id
                 WHERE p.available AND NOT p.excluded AND p.model!='' AND (
                   q.photo_id IS NOT NULL OR f.photo_id IS NOT NULL OR c.photo_id IS NOT NULL
                   OR EXISTS (SELECT 1 FROM regions r JOIN labels l ON l.region_id=r.id
                       WHERE r.photo_id=p.id AND r.model='manual' AND r.manual_model IS NULL))"""
    refreshing = False
    last = ""
    while batch := db.execute(f"{pending} AND p.id>? ORDER BY p.id LIMIT 32", (last,)).fetchall():
        last = batch[-1][0]
        for row in batch:
            pid, source, drawings, rescan, check_faces = row
            saved = saved_regions(db, pid)
            try:
                jpeg = Path(source).read_bytes()
            except FileNotFoundError:
                continue
            with Image.open(BytesIO(jpeg)) as image:
                people = []
                evidence = []
                matches = {}
                previous: set[str] = set()
                cats = [s for s in saved if s.automatic_cat]
                cat_regions = [s.region for s in cats]
                rejected: list[Box] = []
                if drawings is not None:
                    # No old box can veto a detection. Only pre-upgrade people
                    # can be replaced; later drawings get the usual crop check.
                    people = analysis.people(image)
                    old_drawings = set(json.loads(drawings))
                    previous = {
                        s.id
                        for s in saved
                        if s.region.kind == "person"
                        and (s.region.model != "manual" or s.id in old_drawings)
                    }
                    matches = matching_reviews(analysis, image, people, saved, previous)
                elif check_faces:
                    # Don't let an old false positive suppress a new face or dispute a drawing.
                    faces = [
                        s
                        for s in saved
                        if s.id.startswith("worker:")
                        and s.region.model.startswith("yunet")
                        and not s.identity_reviewed
                    ]
                    if faces and cats:
                        separated = {i for i, s in enumerate(faces) if s.separations != "[]"}
                        old = analysis.cat_faces(
                            image, [s.region for s in faces], cat_regions, separated
                        )
                        previous = {faces[i].id for i in old}
                        rejected = list(old.values())
                remaining = [s for s in saved if s.id not in previous]
                if rescan:
                    people, evidence = rescan_faces(analysis, image, remaining)
                if people and cats:
                    separated = {i for i, s in matches.items() if s.separations != "[]"}
                    found = analysis.cat_faces(image, people, cat_regions, separated)
                    for i, item in matches.items():
                        if item.identity_reviewed or item.region.model == "manual":
                            found.pop(i, None)
                    if found:
                        rejected.extend(found.values())
                        people = [r for i, r in enumerate(people) if i not in found]
                        if drawings is not None:
                            matches = matching_reviews(analysis, image, people, saved, previous)
                head = None
                if rejected:
                    known = [s.region for s in remaining if s.region.kind == "person"]
                    bodies, head = analysis.cat_face_context(
                        image, rejected, known + people, cat_regions
                    )
                    people.extend(bodies)
                updates = drawing_updates(analysis, image, remaining, people, rescan=rescan)
            with write_snapshot(db):
                if db.execute(f"{pending} AND p.id=?", (pid,)).fetchone() != row:
                    continue
                if saved_regions(db, pid) != saved:
                    continue  # Another drawing or review may change face ownership.
                db.executemany(
                    "UPDATE regions SET manual_model=?,embedding=?,manual_conflict=? WHERE id=?",
                    updates,
                )
                if drawings is not None:
                    if not refreshing:
                        # A changed example can invalidate a guess on any other photo.
                        # Withdraw guesses until suggestions() rebuilds them at the end.
                        db.execute("""UPDATE regions SET suggested_name=NULL
                            WHERE kind='person' AND suggested_name IS NOT NULL""")
                        refreshing = True
                    replace_people(db, pid, people, previous, matches)
                    db.execute("DELETE FROM worker_people_refresh WHERE photo_id=?", (pid,))
                else:
                    for rid in previous:
                        discard_region(db, rid)
                    db.executemany("UPDATE regions SET model=?,embedding=? WHERE id=?", evidence)
                    if people:
                        written = save_detections(db, pid, people, remaining)
                        if rescan and written:
                            # On upgrades that skipped the previous release, the migration
                            # ran before this photo gained its missing face.
                            db.execute(REMOVE_REDUNDANT_BODIES, (pid,))
                    if rescan:
                        db.execute("DELETE FROM worker_face_rescan WHERE photo_id=?", (pid,))
                if head is not None and not any(s.region.model == "manual" for s in remaining):
                    changed = db.execute(
                        """UPDATE regions SET cat_head=? WHERE id=?
                           AND (cat_head IS NULL OR cat_head='null')""",
                        (json.dumps(head), cats[0].id),
                    ).rowcount
                    if changed:
                        queue_small_head(db, pid, cats[0].region.box, head)
                if check_faces:
                    db.execute("DELETE FROM worker_cat_faces WHERE photo_id=?", (pid,))


class SavedRegion(NamedTuple):
    id: str
    region: Region
    label: str | None
    manual_model: str | None
    conflict: bool
    background: bool
    pin: str | None
    rejections: str
    separations: str
    evidence: bytes | None

    @property
    def automatic_cat(self) -> bool:
        return self.region.model == CAT_MODEL and self.id.startswith("worker:")

    @property
    def identity_reviewed(self) -> bool:
        # Keeping two appearances apart doesn't confirm that either is a person.
        return bool(self.label or self.pin or self.rejections != "[]")

    @property
    def reviewed(self) -> bool:
        return self.identity_reviewed or self.separations != "[]"


def saved_regions(db: sqlite3.Connection, pid: str) -> list[SavedRegion]:
    rows = db.execute(
        """SELECT r.id,r.kind,r.model,r.x,r.y,r.w,r.h,l.name,r.manual_model,r.manual_conflict,
                  r.background,CASE WHEN r.cluster_id GLOB 'manual:*' THEN r.cluster_id END,
                  (SELECT json_group_array(name) FROM rejections WHERE region_id=r.id),
                  (SELECT json_group_array(json_array(decision,side)) FROM subject_separations
                   WHERE region_id=r.id),
                  CASE WHEN typeof(r.embedding)='blob' AND length(r.embedding)=512
                    AND (r.model=?1 OR (r.model='manual' AND r.manual_model=?1
                         AND l.name IS NOT NULL AND NOT r.manual_conflict)) THEN r.embedding END
           FROM classified_regions r LEFT JOIN labels l ON l.region_id=r.id
           WHERE r.photo_id=?2 ORDER BY r.id""",
        (PERSON_MODEL, pid),
    )
    return [
        SavedRegion(rid, Region(kind, (x, y, w, h), model), *review)
        for rid, kind, model, x, y, w, h, *review in rows
    ]


def cat_changes(
    cats: list[SavedRegion], fresh: list[Region], size: tuple[int, int]
) -> tuple[set[str], list[Region]]:
    # Both generations share the same recognition model. Rerun the detector, but
    # leave a reproduced crop (including its own hint and reviews) entirely alone.
    old = {s.id: s.region.box for s in cats if s.automatic_cat}
    removed = set(old)
    added = []
    for cat in fresh:
        exact = next((rid for rid, box in old.items() if box == cat.box), None)
        if exact is not None:
            removed.remove(exact)
            continue
        close = [rid for rid, box in old.items() if same_crop(box, cat.box, size)]
        if len(close) == 1 and sum(same_crop(old[close[0]], r.box, size) for r in fresh) == 1:
            removed.remove(close[0])
            continue
        # Two curled-up cats can overlap substantially. A drawing can claim only
        # its closest new detection, and not a better match for a saved cat.
        for drawing in cats:
            if drawing.region.model != "manual":
                continue
            box = drawing.region.box
            score = box_iou(cat.box, box)
            if (
                score >= 0.5
                and all(box_iou(cat.box, b) <= score for b in old.values())
                and all(box_iou(r.box, box) < score for r in fresh if r is not cat)
            ):
                break
        else:
            added.append(cat)
    return removed, added


def same_crop(a: Box, b: Box, size: tuple[int, int]) -> bool:
    # Inference on another CPU can shift coordinates by fractions of a pixel.
    def edges(box: Box) -> Box:
        x, y, w, h = box
        return x, y, x + w, y + h

    return all(abs(x - y) * n < 1 for x, y, n in zip(edges(a), edges(b), size * 2, strict=True))


def rescan_faces(
    analysis: Analyzer, image: Image.Image, saved: list[SavedRegion]
) -> tuple[list[Region], list[tuple[str, bytes, str]]]:
    known = [s for s in saved if s.region.kind == "person" and s.region.model != BODY_MODEL]
    faces = analysis.retry_faces(image, [s.region for s in known])
    # Keep the original boxes, IDs and reviews. Only fill missing vectors.
    evidence = [
        (PERSON_MODEL, face.embedding.tobytes(), item.id)
        for item, face in zip(known, faces[: len(known)], strict=True)
        if item.region.model == FACE_ONLY_MODEL and face.embedding is not None
    ]
    return faces[len(known) :], evidence


def drawing_updates(
    analysis: Analyzer,
    image: Image.Image,
    saved: list[SavedRegion],
    detected: list[Region],
    *,
    rescan: bool,
) -> list[tuple[str, bytes | None, bool, str]]:
    context = [s.region for s in saved] + detected
    updates = []
    for item in saved:
        r = item.region
        if r.model != "manual" or not item.label:
            continue
        if item.manual_model is not None and not (
            rescan and r.kind == "person" and item.evidence is None and not item.conflict
        ):
            continue
        others = [other for other in context if other.kind == r.kind and other is not r]
        vector, conflict = analysis.recognize_drawing(image, r, others)
        key = PERSON_MODEL if r.kind == "person" else CAT_MODEL
        blob = vector.tobytes() if vector is not None else None
        updates.append((key, blob, conflict, item.id))
    return updates


def matching_reviews(
    analysis: Analyzer,
    image: Image.Image,
    detections: list[Region],
    saved: list[SavedRegion],
    previous: set[str],
) -> dict[int, SavedRegion]:
    candidates = match_faces(detections, [s.region for s in saved])
    matches = {}
    for i, j in candidates.items():
        item = saved[j]
        if item.id not in previous:
            continue
        # A previous crop may have found a rival that full-frame detection missed.
        if item.conflict and not analysis.confirms_drawing(
            image, item.region, detections[i], detections[:i] + detections[i + 1 :]
        ):
            continue
        matches[i] = item
    return matches


def replace_people(
    db: sqlite3.Connection,
    pid: str,
    detections: list[Region],
    previous: set[str],
    matches: dict[int, SavedRegion],
) -> None:
    # Retire the old rows first: a fresh body can have the same deterministic
    # ID as a named fallback, but must not inherit its name or rejections.
    retained = {item.id for item in matches.values()}
    for rid in previous - retained:
        discard_region(db, rid)
    for i, detection in enumerate(detections):
        if i in matches:
            update_face(db, matches[i], detection)
        else:
            save_region(db, pid, detection)
    clear_background_names(db, pid)


def update_face(db: sqlite3.Connection, saved: SavedRegion, face: Region) -> None:
    # Keep the ID and explicit reviews. Prefer fresh evidence; a compatible
    # alignment of this same face can still support a weaker redetection.
    blob = face.embedding.tobytes() if face.embedding is not None else saved.evidence
    model = PERSON_MODEL if blob is not None else FACE_ONLY_MODEL
    invalidate_match(db, saved.id)
    db.execute(
        """UPDATE regions SET x=?,y=?,w=?,h=?,model=?,embedding=?,manual_model=NULL,
                  manual_conflict=0,suggested_name=NULL,cluster_id=? WHERE id=?""",
        (*face.box, model, blob, saved.pin, saved.id),
    )


def save_detections(
    db: sqlite3.Connection, pid: str, detections: list[Region], saved: list[SavedRegion]
) -> set[str]:
    # Drawings added before initial indexing finishes aren't part of the upgrade.
    protected = {
        s.id for s in saved if s.reviewed and not s.background and s.region.kind == "person"
    }
    written = set()
    matches, conflicts = match_drawings(detections, [s.region for s in saved])
    for index, match in matches:
        r = detections[index]
        if match is not None and (not saved[match].label or saved[match].conflict):
            continue  # A split can leave an intentionally unnamed drawing.
        guard = bool(protected) and r.kind == "person" and r.model != BODY_MODEL
        if guard:
            db.execute("SAVEPOINT detection")
        if match is None:
            # A drawing added during inference wasn't visible to cat_face_context.
            if r.cat_head is not None and any(s.region.model == "manual" for s in saved):
                r = replace(r, cat_head=None)
            rid = save_region(db, pid, r)
        else:
            rid = saved[match].id
            update_face(db, saved[match], r)
        if guard:
            # A larger detection can make another face background. Never hide
            # a human decision, including one on the drawing we just replaced.
            hidden = db.execute(
                "SELECT id FROM classified_regions WHERE photo_id=? AND background", (pid,)
            )
            conflict = any(old in protected for (old,) in hidden)
            if conflict:
                db.execute("ROLLBACK TO detection")
            db.execute("RELEASE detection")
            if conflict:
                continue
        written.add(rid)
    db.executemany(
        """UPDATE regions SET manual_conflict=1,manual_model=?,embedding=NULL WHERE id=?""",
        ((PERSON_MODEL, saved[i].id) for i in conflicts),
    )
    return written


def find_cat_heads(db: sqlite3.Connection, analysis: Analyzer) -> None:
    pending = f"""SELECT p.id,p.source,p.thumb,q.photo_id FROM photos p
                  LEFT JOIN worker_cat_head_retry q ON q.photo_id=p.id
                  WHERE p.available AND NOT p.excluded AND EXISTS (
                      SELECT 1 FROM regions r WHERE r.photo_id=p.id AND {AUTOMATIC_CAT}
                          AND (r.cat_head IS NULL OR q.photo_id IS NOT NULL))"""
    finder = CatHeadFinder()
    last = ""
    while batch := db.execute(
        f"{pending} AND p.id>? ORDER BY p.id LIMIT 32", (CAT_MODEL, last)
    ).fetchall():
        last = batch[-1][0]
        for row in batch:
            pid, source, thumb, retry = row
            regions = head_regions(db, pid)
            cats = [r for r in regions if r.needs_head(retry is not None)]
            proposals: dict[str, Box | None] = {}
            if cats:
                thumbnail = Path(thumb) if thumb else None
                try:
                    with Image.open(source) as image:
                        for cat in cats:
                            neighbors = [r for r in regions if r is not cat]
                            proposals[cat.id] = find_cat_head(
                                finder, analysis, image, cat, thumbnail, neighbors
                            )
                except FileNotFoundError:
                    continue
            # Compare all claims before saving any. Two overlapping head windows
            # can straddle adjacent body boxes; neither cat should win by ID.
            updates = []
            for cat in cats:
                head = proposals[cat.id]
                if head is not None and any(
                    other is not None and rid != cat.id and overlaps_head(head, other)
                    for rid, other in proposals.items()
                ):
                    head = cat.head
                if cat.saved is None or head != cat.head:
                    updates.append((json.dumps(head), cat.id))
            with write_snapshot(db):
                if db.execute(f"{pending} AND p.id=?", (CAT_MODEL, pid)).fetchone() != row:
                    continue
                if head_regions(db, pid) != regions:
                    continue  # A drawing or deletion can change ownership.
                db.executemany("UPDATE regions SET cat_head=? WHERE id=?", updates)
                db.execute("DELETE FROM worker_cat_head_retry WHERE photo_id=?", (pid,))


def find_cat_head(
    finder: CatHeadFinder,
    analysis: Analyzer,
    image: Image.Image,
    cat: HeadRegion,
    thumbnail: Path | None,
    neighbors: list[HeadRegion],
) -> Box | None:
    group = any(not other.background for other in neighbors)

    def verify(head: Box, needs_evidence: bool) -> bool:
        if not owns_cat_head(head, cat.box, neighbors):
            return False
        return not (group or needs_evidence) or analysis.confirms_cat_head(image, head)

    return finder.locate(image, cat.box, previous=cat.head, thumbnail=thumbnail, verify=verify)


class HeadRegion(NamedTuple):
    id: str
    kind: str
    model: str
    box: Box
    saved: str | None
    background: bool

    @property
    def head(self) -> Box | None:
        if self.saved is None or self.saved == "null":
            return None
        try:
            values = json.loads(self.saved)
            if not isinstance(values, list):
                return None
            x, y, w, h = map(float, values)
        except TypeError, ValueError, OverflowError:
            return None
        if 0 <= x < x + w <= 1.000000001 and 0 <= y < y + h <= 1.000000001:
            return x, y, w, h
        return None

    def needs_head(self, retry: bool) -> bool:
        if self.kind != "cat" or self.model != CAT_MODEL or not self.id.startswith("worker:"):
            return False
        # SQL NULL is pending. JSON null is a recorded miss, only revisited on upgrade.
        head = self.head
        return self.saved is None or (retry and (head is None or small_head(head, self.box)))


def head_regions(db: sqlite3.Connection, pid: str) -> list[HeadRegion]:
    return [
        HeadRegion(rid, kind, model, (x, y, w, h), head, background)
        for rid, kind, model, x, y, w, h, head, background in db.execute(
            """SELECT id,kind,model,x,y,w,h,cat_head,background FROM classified_regions
               WHERE photo_id=? ORDER BY id""",
            (pid,),
        )
    ]


def owns_cat_head(head: Box, body: Box, neighbors: list[HeadRegion]) -> bool:
    if not inside(head, body):
        return False
    for other in neighbors:
        # A person's body may surround a cat. Its geometry doesn't locate a face.
        if other.kind == "person" and other.model.startswith("yolox22-person:"):
            continue
        for rival in (other.box, other.head):
            if rival is None or min(rival[2:]) <= 0:
                continue
            if overlaps_head(head, rival):
                return False
    return True


def overlaps_head(head: Box, rival: Box) -> bool:
    return inside(head, rival) or inside(rival, head) or box_iou(head, rival) >= FACE_NMS


def queue_small_head(db: sqlite3.Connection, pid: str, body: Box, head: Box) -> None:
    # A rejected human face can supply a small hint before the general head pass.
    if small_head(head, body):
        db.execute("INSERT OR IGNORE INTO worker_cat_head_retry VALUES(?)", (pid,))


def replace_regions(db: sqlite3.Connection, photo: str, regions: list[Region]) -> None:
    # Only worker-generated IDs can be removed on reanalysis.
    old = {
        r[0]
        for r in db.execute(
            "SELECT id FROM regions WHERE photo_id=? AND id LIKE 'worker:%'", (photo,)
        )
    }
    old.difference_update(save_detections(db, photo, regions, saved_regions(db, photo)))
    db.executemany(
        """DELETE FROM regions WHERE id=? AND id NOT IN (SELECT region_id FROM labels)
           AND id NOT IN (SELECT region_id FROM rejections)
           AND id NOT IN (SELECT region_id FROM subject_separations)
           AND COALESCE(cluster_id,'') NOT GLOB 'manual:*'""",
        ((rid,) for rid in old),
    )
    clear_background_names(db, photo)


def clear_background_names(db: sqlite3.Connection, photo: str) -> None:
    # Detect and recover normally: a new face can reclassify an unchanged neighbor.
    # Clear its names in the same transaction, before it drops out of name_inputs.
    db.execute(
        """DELETE FROM labels WHERE region_id IN
               (SELECT r.id FROM classified_regions r WHERE r.photo_id=? AND r.background)""",
        (photo,),
    )
    db.execute(
        """UPDATE regions SET suggested_name=NULL WHERE id IN
               (SELECT r.id FROM classified_regions r
                WHERE r.photo_id=? AND r.suggested_name IS NOT NULL AND r.background)""",
        (photo,),
    )


def save_region(db: sqlite3.Connection, photo: str, r: Region) -> str:
    key = f"{photo}|{r.kind}|{r.model}|" + "/".join(f"{v:.5f}" for v in r.box)
    rid = "worker:" + hashlib.sha256(key.encode()).hexdigest()
    blob = r.embedding.tobytes() if r.embedding is not None else None
    db.execute(
        """INSERT INTO regions(id,photo_id,kind,x,y,w,h,embedding,model,cat_head)
           VALUES (?,?,?,?,?,?,?,?,?,?)
           ON CONFLICT(id) DO UPDATE SET embedding=excluded.embedding""",
        (rid, photo, r.kind, *r.box, blob, r.model, json.dumps(r.cat_head) if r.cat_head else None),
    )
    if r.kind == "cat" and r.model == CAT_MODEL and r.cat_head is not None:
        queue_small_head(db, photo, r.box, r.cat_head)
    return rid


@contextmanager
def write_snapshot(db: sqlite3.Connection) -> Generator[None]:
    # Re-check input data under a short writer lock after computing outside the transaction.
    with db:
        db.execute("BEGIN IMMEDIATE")
        yield


def score_themes(db: sqlite3.Connection, analysis: Analyzer) -> int:
    scored = 0
    for tid, name, description in db.execute("SELECT id,name,description FROM themes").fetchall():
        prompt = description.strip() or f"a photo of {name.strip()}."
        key = (tid, prompt, analysis.version)
        cached = db.execute(
            "SELECT embedding FROM worker_theme_text WHERE id=? AND prompt=? AND model=?", key
        ).fetchone()
        text = np.frombuffer(cached[0], VECTOR_DTYPE) if cached else analysis.text_vector(prompt)
        with write_snapshot(db):
            if not theme_current(db, tid, name, description):
                continue
            if not cached:
                db.execute("DELETE FROM theme_scores WHERE theme_id=?", (tid,))
                db.execute(
                    "INSERT OR REPLACE INTO worker_theme_text VALUES (?,?,?,?)",
                    (*key, text.tobytes()),
                )
        last = ""
        while True:
            batch = db.execute(
                """SELECT id,embedding FROM photos p
                   WHERE id>? AND available AND embedding IS NOT NULL AND model=?
                   AND NOT EXISTS(SELECT 1 FROM theme_scores WHERE theme_id=? AND photo_id=p.id)
                   ORDER BY id LIMIT 256""",
                (last, analysis.version, tid),
            ).fetchall()
            if not batch:
                break
            last = batch[-1][0]
            scores = [
                (tid, theme_score(text, np.frombuffer(b, VECTOR_DTYPE)), pid, analysis.version, b)
                for pid, b in batch
            ]
            with write_snapshot(db):
                if not theme_current(db, tid, name, description):
                    break
                scored += db.executemany(
                    """INSERT OR REPLACE INTO theme_scores(photo_id,theme_id,score)
                       SELECT id,?,? FROM photos
                       WHERE id=? AND available AND model=? AND embedding=?""",
                    scores,
                ).rowcount
    return scored


def theme_current(db: sqlite3.Connection, tid: int, name: str, description: str) -> bool:
    saved: object = db.execute("SELECT name,description FROM themes WHERE id=?", (tid,)).fetchone()
    return (name, description) == saved


Decisions = dict[str, set[tuple[str, int]]]
NameRow = tuple[str, str, str, str, bytes | None, str | None, str | None]


def suggestions(db: sqlite3.Connection) -> None:
    rows, rejected, decisions = name_inputs(db)
    galleries: dict[str, list[tuple[str, str, Vector]]] = defaultdict(list)
    confirmed: set[tuple[str, int, str]] = set()
    occupied = set()
    for rid, kind, model, pid, blob, label, _ in rows:
        if not label:
            continue
        key = label.translate(ASCII_LOWER)
        occupied.add((kind, pid, key))
        confirmed.update((d, side, key) for d, side in decisions.get(rid, ()))
        if blob is not None:
            galleries[model].append((pid, label, np.frombuffer(blob, VECTOR_DTYPE)))

    # Evaluate competing guesses together: bulk review must never present the same
    # name twice in one photo or on opposite sides of a human separation.
    proposed = {}
    photos: Counter[tuple[str, str, str]] = Counter()
    sides: set[tuple[str, int, str]] = set()
    for rid, kind, model, pid, blob, label, _ in rows:
        if label or blob is None:
            continue
        name = candidate(galleries[model], model, pid, np.frombuffer(blob, VECTOR_DTYPE))
        if not name:
            continue
        key = name.translate(ASCII_LOWER)
        if (
            (rid, key) in rejected
            or (kind, pid, key) in occupied
            or any((d, 1 - side, key) in confirmed for d, side in decisions.get(rid, ()))
        ):
            continue
        proposed[rid] = name
        photos[kind, pid, key] += 1
        sides.update((d, side, key) for d, side in decisions.get(rid, ()))

    updates = []
    for rid, kind, _, pid, _, label, old in rows:
        if label:
            continue
        name = proposed.get(rid)
        if name:
            key = name.translate(ASCII_LOWER)
            if photos[kind, pid, key] > 1 or any(
                (decision, 1 - side, key) in sides for decision, side in decisions.get(rid, ())
            ):
                name = None
        if old != name:
            updates.append((name, rid))
    if updates:
        with write_snapshot(db):
            # Concurrent edits queue another pass. Don't restore a superseded name.
            if name_inputs(db) == (rows, rejected, decisions):
                db.executemany("UPDATE regions SET suggested_name=? WHERE id=?", updates)


def name_inputs(db: sqlite3.Connection) -> tuple[list[NameRow], set[tuple[str, str]], Decisions]:
    # A drawing keeps its provenance and can supply evidence only while named.
    rows: list[NameRow] = db.execute(
        """SELECT r.id,r.kind,coalesce(r.manual_model,r.model),r.photo_id,
                  CASE WHEN NOT p.excluded AND (r.model IN (?1,?2) OR
                     (r.model='manual' AND typeof(r.embedding)='blob' AND (
                       (r.kind='person' AND r.manual_model=?1 AND length(r.embedding)=512) OR
                       (r.kind='cat' AND r.manual_model=?2 AND length(r.embedding)=2048))))
                  THEN r.embedding END,
                  l.name,r.suggested_name FROM classified_regions r
           JOIN photos p ON p.id=r.photo_id LEFT JOIN labels l ON l.region_id=r.id
           WHERE NOT r.background AND p.available
               AND (l.name IS NOT NULL OR (r.model<>'manual' AND r.embedding IS NOT NULL
               AND COALESCE(r.cluster_id,'') NOT GLOB 'manual:*')) ORDER BY r.id""",
        (PERSON_MODEL, CAT_MODEL),
    ).fetchall()
    rejected: set[tuple[str, str]] = set(db.execute("SELECT region_id,lower(name) FROM rejections"))
    return rows, rejected, separations(db)


def candidate(
    gallery: list[tuple[str, str, Vector]], model: str, photo: str, vector: Vector
) -> str | None:
    matches: dict[str, dict[str, float]] = defaultdict(dict)
    display: dict[str, str] = {}
    for pid, name, anchor in gallery:
        if pid != photo:
            key = name.translate(ASCII_LOWER)  # Match SQLite NOCASE, not Unicode case folding.
            display[key] = min(display.get(key, name), name)
            scores_by_photo = matches[key]
            scores_by_photo[pid] = max(float(vector @ anchor), scores_by_photo.get(pid, -1.0))
    # Require two independent positives; even a single near tie from a rival vetoes the name.
    ranked = sorted(((max(v.values()), k) for k, v in matches.items()), reverse=True)
    if ranked:
        _, key = ranked[0]
        scores = sorted(matches[key].values(), reverse=True)
        runner = ranked[1][0] if len(ranked) > 1 else -1.0
        floor = NAME_FLOORS[model]
        if len(scores) >= 2 and scores[1] >= floor and scores[1] - runner >= 0.08:
            return display[key]
    return None


# Unnamed identity floors: seeding a core, joining it, and proposing merges for review.
IDENTITIES = (
    ("person", PERSON_MODEL, 128, (0.70, 0.58, 0.48)),
    ("cat", CAT_MODEL, 512, (0.90, 0.80, 0.50)),
)
SubjectRow = tuple[str, str, bytes, str | None]


def cluster_subjects(db: sqlite3.Connection) -> None:
    # A concurrent review can invalidate a core, not just the changed row. Recompute
    # once on conflict; subsequent edits already queued another pass.
    for _ in range(2):
        rows, decisions = subject_inputs(db)
        proposed = {}
        pairs = []
        for (_, _, _, floors), items in zip(IDENTITIES, rows, strict=True):
            if len(items) < 2:
                continue
            groups, matches = group_model(items, decisions, *floors)
            proposed.update(groups)
            pairs.extend(matches)

        with write_snapshot(db):
            if subject_inputs(db) != (rows, decisions):
                continue
            stale = dict(
                db.execute("SELECT id,cluster_id FROM regions WHERE cluster_id GLOB 'auto:*'")
            )
            updates = [(key, rid) for rid, key in proposed.items() if stale.pop(rid, None) != key]
            db.executemany(
                "UPDATE regions SET cluster_id=? WHERE id=?",
                chain(updates, ((None, rid) for rid in stale)),
            )
            db.execute("DELETE FROM subject_matches")
            db.executemany(
                "INSERT INTO subject_matches(region_id,pair,group_size) VALUES(?,?,?)",
                (
                    (rid, rank, len(group))
                    for rank, (_, first, second) in enumerate(sorted(pairs, reverse=True), 1)
                    for group in (first, second)
                    for rid in group
                ),
            )
            return


def group_model(
    items: list[SubjectRow],
    decisions: Decisions,
    seed_floor: float,
    support_floor: float,
    review_floor: float,
) -> tuple[dict[str, str], list[tuple[float, list[str], list[str]]]]:
    vectors = np.stack([np.frombuffer(row[2], VECTOR_DTYPE) for row in items])
    with np.errstate(over="ignore", invalid="ignore"):
        norms = np.linalg.norm(vectors, axis=1)
    valid = np.isfinite(norms) & (norms > 1e-8)
    vectors[~valid] = 0
    vectors /= np.where(valid, norms, 1)[:, None]

    singles = []
    pinned: dict[str, Group] = {}
    for i, (rid, photo, _, pin) in enumerate(items):
        group = Group([i], {photo}, decisions.get(rid, set()).copy())
        if pin is None:
            singles.append(group)
        elif pin in pinned:
            pinned[pin].extend(group)
        else:
            pinned[pin] = group
    groups = identity_groups(vectors, singles, seed_floor, support_floor)
    proposed: dict[str, str] = {}
    for group in groups:
        if len(group.members) > 1:
            seed = items[group.members[0]][0]
            key = "auto:" + hashlib.sha256(seed.encode()).hexdigest()
            proposed.update((items[i][0], key) for i in group.members)

    groups.extend(pinned.values())
    pairs = [
        (score, [items[i][0] for i in first.members], [items[i][0] for i in second.members])
        for score, first, second in possible_merges(vectors, groups, review_floor)
    ]
    return proposed, pairs


def subject_inputs(
    db: sqlite3.Connection,
) -> tuple[list[list[SubjectRow]], Decisions]:
    # Old manual groups lack a record of what was split off. Don't recommend
    # merging them back. New pins can be compared but never regrouped automatically.
    sql = """SELECT r.id,r.photo_id,r.embedding,
                    CASE WHEN r.cluster_id GLOB 'manual:*' THEN r.cluster_id END
             FROM classified_regions r JOIN photos p ON p.id=r.photo_id
             WHERE NOT r.background AND p.available AND NOT p.excluded AND r.kind=? AND r.model=?
               AND typeof(r.embedding)='blob' AND length(r.embedding)=?
               AND (r.cluster_id IS NULL OR r.cluster_id GLOB 'auto:*'
                    OR r.cluster_id GLOB 'manual:merge:*' OR r.cluster_id GLOB 'manual:split:*')
               AND r.suggested_name IS NULL
               AND NOT EXISTS(SELECT 1 FROM labels WHERE region_id=r.id)
             ORDER BY r.id"""
    rows: list[list[SubjectRow]] = [
        db.execute(sql, (kind, model, dims * 4)).fetchall() for kind, model, dims, _ in IDENTITIES
    ]
    return rows, separations(db)


def separations(db: sqlite3.Connection) -> Decisions:
    decisions: Decisions = defaultdict(set)
    for rid, decision, side in db.execute(
        "SELECT region_id,decision,side FROM subject_separations"
    ):
        decisions[rid].add((decision, side))
    return decisions


if __name__ == "__main__":
    try:
        run(Path(os.environ.get("DATA_DIR", "/data")))
    except (OSError, sqlite3.Error, ValueError) as exc:
        sys.exit(f"Analysis not completed: {exc}")
