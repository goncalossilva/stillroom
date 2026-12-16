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
from io import BytesIO
from itertools import chain
from pathlib import Path
from string import ascii_lowercase, ascii_uppercase
from typing import NamedTuple

import numpy as np
from PIL import Image

from .cat_head import CatHeadFinder
from .dates import filename_date
from .inference import (
    BODY_MODEL,
    CAT_MODEL,
    FACE_ONLY_MODEL,
    PERSON_MODEL,
    SECOND_FACE_EDGE,
    VECTOR_DTYPE,
    Analyzer,
    Region,
    Vector,
    duplicate_cats,
    match_drawings,
    theme_score,
)
from .library import connect
from .models import MODEL_DIR
from .subjects import Group, identity_groups, possible_merges

ASCII_LOWER = str.maketrans(ascii_uppercase, ascii_lowercase)
NAME_FLOORS = {PERSON_MODEL: 0.52, CAT_MODEL: 0.80}

AUTOMATIC_CAT = "r.kind='cat' AND r.model=? AND r.id GLOB 'worker:*' AND r.w>0 AND r.h>0"
CAT_RECOVERY_CANDIDATE = """p.available AND p.model!=''
    AND NOT EXISTS(SELECT 1 FROM regions WHERE photo_id=p.id AND kind='cat')"""

LEGACY_FACE_MISSES = {
    "yolox22-person:v1": BODY_MODEL,
    "yolox22-person:v2": BODY_MODEL,
    "yunet23:v1": FACE_ONLY_MODEL,
    "yunet23:v2": FACE_ONLY_MODEL,
    "yunet23:v3": FACE_ONLY_MODEL,
    PERSON_MODEL: FACE_ONLY_MODEL,
}
# A confirmed face may gain a vector for the same box. Never reinterpret a named body.
FACE_RETRYABLE = f"""r.embedding IS NULL AND (NOT r.background OR r.model GLOB 'yolox22-person:*')
    AND r.model IN ({",".join("?" for _ in LEGACY_FACE_MISSES)})
    AND r.suggested_name IS NULL AND COALESCE(r.cluster_id,'') NOT GLOB 'manual:*'
    AND (l.name IS NULL OR r.model GLOB 'yunet*')
    AND NOT EXISTS(SELECT 1 FROM rejections WHERE region_id=r.id)
    AND NOT EXISTS(SELECT 1 FROM subject_separations WHERE region_id=r.id)"""


def run(data: Path, *, model_dir: Path = MODEL_DIR) -> None:
    data = data.resolve(strict=True)
    with (data / "worker.lock").open("a") as lock, closing(connect(data)) as db:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        worker_tables(db)
        if not db.execute("SELECT 1 FROM photos WHERE available LIMIT 1").fetchone():
            return
        recover_dates(db)
        cleanup_cat_boxes(db)
        analysis = Analyzer(model_dir)
        recover_cats(db, analysis)
        analyzed = analyze_photos(db, analysis)
        recover_faces(db, analysis)
        extend_regions(db, analysis)
        analysis.release_image_models()
        find_cat_heads(db)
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
    # Excluded photos wait in the snapshots until they are included again.
    snapshot_photos(
        db,
        "worker_face_recovery",
        "SELECT id FROM photos WHERE available AND model!='' AND max(width,height)>?",
        (SECOND_FACE_EDGE,),
    )
    snapshot_photos(
        db, "worker_cat_recovery", f"SELECT p.id FROM photos p WHERE {CAT_RECOVERY_CANDIDATE}"
    )
    snapshot_photos(
        db,
        "worker_cat_cleanup",
        f"""SELECT r.photo_id FROM regions r WHERE {AUTOMATIC_CAT}
            GROUP BY r.photo_id HAVING count(*) > 1""",
        (CAT_MODEL,),
    )
    snapshot_photos(
        db,
        "worker_cat_head_recovery",
        """SELECT DISTINCT photo_id FROM regions
           WHERE kind='cat' AND model=? AND cat_head IS NOT NULL""",
        (CAT_MODEL,),
    )


def snapshot_photos(
    db: sqlite3.Connection, table: str, query: str, params: tuple[str | int, ...] = ()
) -> None:
    if db.execute("SELECT 1 FROM sqlite_schema WHERE name=?", (table,)).fetchone():
        return
    with write_snapshot(db):
        db.execute(f"""CREATE TABLE {table}(
            photo_id TEXT PRIMARY KEY REFERENCES photos(id) ON DELETE CASCADE)""")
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


def cleanup_cat_boxes(db: sqlite3.Connection) -> None:
    # Commit each batch of removals and its progress together, without running inference.
    while True:
        with write_snapshot(db):
            batch = db.execute("""SELECT q.photo_id FROM worker_cat_cleanup q
                JOIN photos p ON p.id=q.photo_id WHERE p.available AND NOT p.excluded
                ORDER BY q.photo_id LIMIT 32""").fetchall()
            if not batch:
                return
            for (pid,) in batch:
                cleanup_photo_cats(db, pid)
            db.executemany("DELETE FROM worker_cat_cleanup WHERE photo_id=?", batch)


def cleanup_photo_cats(db: sqlite3.Connection, pid: str) -> None:
    rows = db.execute(
        f"""SELECT r.id,r.x,r.y,r.w,r.h FROM regions r
            WHERE r.photo_id=? AND {AUTOMATIC_CAT} ORDER BY r.id""",
        (pid, CAT_MODEL),
    ).fetchall()
    boxes = [(x, y, w, h) for _, x, y, w, h in rows]
    for i in duplicate_cats(boxes):
        rid = rows[i][0]
        # Reviews belong to the exact crop. Never transfer them to the surviving region.
        db.execute("DELETE FROM labels WHERE region_id=?", (rid,))
        db.execute("DELETE FROM rejections WHERE region_id=?", (rid,))
        # Remove both sides of stale pairs even if the worker stops before regrouping.
        db.execute(
            """DELETE FROM subject_matches WHERE pair IN
               (SELECT pair FROM subject_matches WHERE region_id=?)""",
            (rid,),
        )
        db.execute("DELETE FROM regions WHERE id=?", (rid,))


def recover_cats(db: sqlite3.Connection, analysis: Analyzer) -> None:
    pending = f"""SELECT q.photo_id,p.source FROM worker_cat_recovery q
                  JOIN photos p ON p.id=q.photo_id
                  WHERE {CAT_RECOVERY_CANDIDATE} AND NOT p.excluded"""
    last = ""
    while True:
        batch = db.execute(
            f"{pending} AND q.photo_id>? ORDER BY q.photo_id LIMIT 32", (last,)
        ).fetchall()
        if not batch:
            return
        last = batch[-1][0]
        for pid, source in batch:
            try:
                jpeg = Path(source).read_bytes()
            except FileNotFoundError:
                continue
            with Image.open(BytesIO(jpeg)) as image:
                cats = analysis.regions(image, cats_only=True)
            with write_snapshot(db):
                # A delete, exclusion or hand-drawn cat during inference takes precedence.
                if not db.execute(
                    f"{pending} AND q.photo_id=? AND p.source=?", (pid, source)
                ).fetchone():
                    continue
                for cat in cats:
                    save_region(db, pid, cat)
                db.execute("DELETE FROM worker_cat_recovery WHERE photo_id=?", (pid,))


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
                db.execute("DELETE FROM theme_scores WHERE photo_id=?", (digest,))
            done += 1


def recover_faces(db: sqlite3.Connection, analysis: Analyzer) -> None:
    last = ""
    while True:
        batch = db.execute(
            f"""SELECT p.id,p.source FROM photos p WHERE p.id>? AND p.available AND NOT p.excluded
                AND EXISTS(SELECT 1 FROM classified_regions r LEFT JOIN labels l ON l.region_id=r.id
                    WHERE r.photo_id=p.id AND r.kind='person' AND {FACE_RETRYABLE})
                ORDER BY p.id LIMIT 32""",
            (last, *LEGACY_FACE_MISSES),
        ).fetchall()
        if not batch:
            return
        last = batch[-1][0]
        for pid, source in batch:
            retry_photo_faces(db, analysis, pid, source)


def retry_photo_faces(db: sqlite3.Connection, analysis: Analyzer, pid: str, source: str) -> None:
    context = f"""SELECT r.id,r.model,r.x,r.y,r.w,r.h,r.embedding,l.name,({FACE_RETRYABLE})
                  FROM classified_regions r JOIN photos p ON p.id=r.photo_id
                  LEFT JOIN labels l ON l.region_id=r.id
                  WHERE p.id=? AND p.available AND NOT p.excluded AND p.source=?
                  AND r.kind='person' ORDER BY r.id"""
    key = (*LEGACY_FACE_MISSES, pid, source)
    rows = db.execute(context, key).fetchall()
    skip = {i for i, row in enumerate(rows) if not row[-1]}
    if len(skip) == len(rows):
        return

    # Normalize old tags even on context-only rows so they still claim faces.
    people = []
    for _, model, x, y, w, h, blob, _, _ in rows:
        if blob is None or model != PERSON_MODEL:
            model = LEGACY_FACE_MISSES.get(model, model)
        vector = np.frombuffer(blob, VECTOR_DTYPE) if blob is not None else None
        people.append(Region("person", (x, y, w, h), model, vector))
    try:
        jpeg = Path(source).read_bytes()
    except FileNotFoundError:
        return
    with Image.open(BytesIO(jpeg)) as image:
        recovered = analysis.recover_faces(image, people, skip=skip)

    hits, misses = [], []
    for i, (row, face) in enumerate(zip(rows, recovered, strict=True)):
        if i in skip:
            continue
        if face.embedding is None:
            # Stamp misses too, without changing their boxes.
            misses.append((people[i].model, row[0]))
        else:
            # Only a body-to-face upgrade needs new geometry. Preserve existing
            # face boxes, their reviews and the prominence of nearby people.
            box = face.box if people[i].model == BODY_MODEL else people[i].box
            hits.append((*box, face.model, face.embedding.tobytes(), row[0]))
    with write_snapshot(db):
        # An edit may protect a target or change who owns a face. Discard the whole photo's
        # retry if its source, ownership context, or eligibility changed during inference.
        if db.execute(context, key).fetchall() != rows:
            return
        db.executemany("UPDATE regions SET model=? WHERE id=?", misses)
        db.executemany("UPDATE regions SET x=?,y=?,w=?,h=?,model=?,embedding=? WHERE id=?", hits)
        clear_background_names(db, pid)


def extend_regions(db: sqlite3.Connection, analysis: Analyzer) -> None:
    # The extra scale runs once on old photos. New drawings can arrive at any
    # time; process both together when they need the same source and context.
    pending = """SELECT p.id,p.source,q.photo_id IS NOT NULL FROM photos p
                 LEFT JOIN worker_face_recovery q ON q.photo_id=p.id
                 WHERE p.available AND NOT p.excluded AND p.model!='' AND (
                   q.photo_id IS NOT NULL OR EXISTS (
                       SELECT 1 FROM regions r JOIN labels l ON l.region_id=r.id
                       WHERE r.photo_id=p.id AND r.model='manual' AND r.manual_model IS NULL))"""
    last = ""
    while batch := db.execute(f"{pending} AND p.id>? ORDER BY p.id LIMIT 32", (last,)).fetchall():
        last = batch[-1][0]
        for pid, source, scan in batch:
            saved = saved_regions(db, pid)
            try:
                jpeg = Path(source).read_bytes()
            except FileNotFoundError:
                continue
            updates = []
            with Image.open(BytesIO(jpeg)) as image:
                for item in saved:
                    r = item.region
                    if r.model != "manual" or item.manual_model is not None or not item.label:
                        continue
                    others = [s.region for s in saved if s.region.kind == r.kind and s is not item]
                    vector, conflict = analysis.recognize_drawing(image, r, others)
                    key = PERSON_MODEL if r.kind == "person" else CAT_MODEL
                    blob = vector.tobytes() if vector is not None else None
                    updates.append((key, blob, conflict, item.id))
                # Review drawings against the new detections, but never reinterpret
                # a confirmed body or treat an unreviewed one as a detected face.
                known = [
                    s.region
                    for s in saved
                    if s.region.kind == "person"
                    and s.region.model != "manual"
                    and (s.region.model != BODY_MODEL or s.protected)
                ]
                faces = analysis.missed_faces(image, known) if scan else []
            with write_snapshot(db):
                if db.execute(f"{pending} AND p.id=?", (pid,)).fetchone() != (pid, source, scan):
                    continue
                if saved_regions(db, pid) != saved:
                    continue  # Another drawing or review may change face ownership.
                db.executemany(
                    "UPDATE regions SET manual_model=?,embedding=?,manual_conflict=? WHERE id=?",
                    updates,
                )
                if scan:
                    if updates:
                        saved = saved_regions(db, pid)
                    save_detections(db, pid, faces, saved)
                    db.execute("DELETE FROM worker_face_recovery WHERE photo_id=?", (pid,))


class SavedRegion(NamedTuple):
    id: str
    region: Region
    label: str | None
    manual_model: str | None
    conflict: bool
    protected: bool


def saved_regions(db: sqlite3.Connection, pid: str) -> list[SavedRegion]:
    rows = db.execute(
        """SELECT r.id,r.kind,r.model,r.x,r.y,r.w,r.h,l.name,r.manual_model,r.manual_conflict,
                  NOT r.background AND (l.name IS NOT NULL OR r.cluster_id GLOB 'manual:*'
                    OR EXISTS(SELECT 1 FROM rejections WHERE region_id=r.id)
                    OR EXISTS(SELECT 1 FROM subject_separations WHERE region_id=r.id))
           FROM classified_regions r LEFT JOIN labels l ON l.region_id=r.id
           WHERE r.photo_id=? ORDER BY r.id""",
        (pid,),
    )
    return [
        SavedRegion(
            rid,
            Region(kind, (x, y, w, h), LEGACY_FACE_MISSES.get(model, model)),
            name,
            attempted,
            bool(conflict),
            bool(protected),
        )
        for rid, kind, model, x, y, w, h, name, attempted, conflict, protected in rows
    ]


def save_detections(
    db: sqlite3.Connection, pid: str, detections: list[Region], saved: list[SavedRegion]
) -> set[str]:
    # Use the same rules if someone draws a box before initial indexing finishes.
    protected = {s.id for s in saved if s.protected and s.region.kind == "person"}
    written = set()
    matches, conflicts = match_drawings(detections, [s.region for s in saved])
    for r, match in matches:
        if match is not None and (not saved[match].label or saved[match].conflict):
            continue  # A split can leave an intentionally unnamed drawing.
        guard = bool(protected) and r.kind == "person" and r.model != BODY_MODEL
        if guard:
            db.execute("SAVEPOINT detection")
        if match is None:
            rid = save_region(db, pid, r)
        else:
            # Keep the ID (and therefore the name and review history). A usable
            # alignment from the drawing can support a weaker detector result.
            rid = saved[match].id
            blob = r.embedding.tobytes() if r.embedding is not None else None
            db.execute(
                """UPDATE regions SET x=?,y=?,w=?,h=?,embedding=coalesce(?5,embedding),
                          model=CASE WHEN ?5 IS NOT NULL OR embedding IS NOT NULL THEN ? ELSE ? END,
                          manual_model=NULL,manual_conflict=0 WHERE id=?""",
                (*r.box, blob, PERSON_MODEL, FACE_ONLY_MODEL, rid),
            )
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


def find_cat_heads(db: sqlite3.Connection) -> None:
    # Only a lone foreground cat can shift the cover. Recheck after inference so a
    # concurrent annotation or deletion wins without locking the catalog during a scan.
    pending = """SELECT r.id,p.id,p.source,r.x,r.y,r.w,r.h,r.cat_head
                 FROM regions r JOIN photos p ON p.id=r.photo_id
                 LEFT JOIN worker_cat_head_recovery q ON q.photo_id=p.id
                 WHERE p.available AND NOT p.excluded AND r.kind='cat' AND r.model=?
                   AND (r.cat_head IS NULL OR q.photo_id IS NOT NULL) AND NOT EXISTS (
                       SELECT 1 FROM classified_regions other WHERE other.photo_id=r.photo_id
                           AND other.id<>r.id AND NOT other.background)"""
    finder = CatHeadFinder()
    last = ""
    while batch := db.execute(
        f"{pending} AND r.id>? ORDER BY r.id LIMIT 32", (CAT_MODEL, last)
    ).fetchall():
        last = batch[-1][0]
        for row in batch:
            rid, pid, source, x, y, w, h, saved = row
            previous = None if saved in (None, "null") else tuple(json.loads(saved))
            try:
                with Image.open(source) as image:
                    head = finder.locate(image, (x, y, w, h), previous=previous)
            except FileNotFoundError:
                continue
            with write_snapshot(db):
                if db.execute(f"{pending} AND r.id=?", (CAT_MODEL, rid)).fetchone() != row:
                    continue
                # JSON null marks an attempted miss; SQL NULL still needs analysis.
                if saved is None or head != previous:
                    db.execute("UPDATE regions SET cat_head=? WHERE id=?", (json.dumps(head), rid))
                db.execute("DELETE FROM worker_cat_head_recovery WHERE photo_id=?", (pid,))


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
        """INSERT INTO regions(id,photo_id,kind,x,y,w,h,embedding,model)
           VALUES (?,?,?,?,?,?,?,?,?)
           ON CONFLICT(id) DO UPDATE SET embedding=excluded.embedding""",
        (rid, photo, r.kind, *r.box, blob, r.model),
    )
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
