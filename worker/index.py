"""Analyze available photos offline: python -m worker.index."""

import fcntl
import hashlib
import json
import os
import sqlite3
import sys
from collections import Counter, defaultdict
from collections.abc import Iterator
from contextlib import closing, contextmanager
from io import BytesIO
from itertools import chain
from pathlib import Path
from string import ascii_lowercase, ascii_uppercase

import numpy as np
from PIL import Image

from .inference import BODY_MODEL, CAT_MODEL, PERSON_MODEL, Analyzer, Region, Vector, theme_score
from .library import connect
from .models import MODEL_DIR
from .subjects import identity_groups

ASCII_LOWER = str.maketrans(ascii_uppercase, ascii_lowercase)


def run(data: Path, *, model_dir: Path = MODEL_DIR) -> None:
    data = data.resolve(strict=True)
    with (data / "worker.lock").open("a") as lock, closing(connect(data)) as db:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        worker_tables(db)
        if not db.execute("SELECT 1 FROM photos WHERE available LIMIT 1").fetchone():
            return
        analysis = Analyzer(model_dir)
        analyzed = analyze_photos(db, analysis)
        recover_faces(db, analysis)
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
            # Detection and identification did not change with the theme encoder.
            # Even an empty set of regions is a completed result for a known photo.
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
    # Old misses have no vector. Retry just those crops once, using the other
    # detections for context. A miss gets the new detector version too.
    old_body = "yolox22-person:v1"
    photos = db.execute(
        """SELECT p.id,p.source FROM photos p WHERE p.available AND EXISTS(
               SELECT 1 FROM regions WHERE photo_id=p.id AND kind='person'
               AND embedding IS NULL AND model IN (?,?))""",
        (PERSON_MODEL, old_body),
    ).fetchall()
    context = """SELECT id,model,x,y,w,h,embedding FROM regions WHERE photo_id=?
                 AND kind='person' ORDER BY id"""
    for pid, source in photos:
        rows = db.execute(context, (pid,)).fetchall()
        people = [
            Region(
                "person",
                (x, y, w, h),
                BODY_MODEL if model == old_body else model,
                np.frombuffer(blob, "<f4") if blob else None,
            )
            for _, model, x, y, w, h, blob in rows
        ]
        try:
            jpeg = Path(source).read_bytes()
        except FileNotFoundError:
            continue
        with Image.open(BytesIO(jpeg)) as image:
            recovered = analysis.recover_faces(image, people)
        # A newly drawn box may claim a recovered face. Keep all existing ids and reviews.
        with write_snapshot(db):
            if db.execute(context, (pid,)).fetchall() != rows:
                continue
            db.executemany(
                """UPDATE regions SET x=?,y=?,w=?,h=?,model=?,embedding=?
                   WHERE id=? AND photo_id=? AND model=? AND embedding IS NULL""",
                [
                    (
                        *face.box,
                        face.model,
                        face.embedding.tobytes() if face.embedding is not None else None,
                        row[0],
                        pid,
                        row[1],
                    )
                    for row, face in zip(rows, recovered, strict=True)
                    if row[-1] is None and row[1] in (PERSON_MODEL, old_body)
                ],
            )


def replace_regions(db: sqlite3.Connection, photo: str, regions: list[Region]) -> None:
    # Human-created rows have no worker: prefix; preserved even when overlapping a machine region.
    old = {
        r[0]
        for r in db.execute(
            "SELECT id FROM regions WHERE photo_id=? AND id LIKE 'worker:%'", (photo,)
        )
    }
    for r in regions:
        key = f"{photo}|{r.kind}|{r.model}|" + "/".join(f"{v:.5f}" for v in r.box)
        rid = "worker:" + hashlib.sha256(key.encode()).hexdigest()
        blob = r.embedding.tobytes() if r.embedding is not None else None
        db.execute(
            """INSERT INTO regions(id,photo_id,kind,x,y,w,h,embedding,model)
               VALUES (?,?,?,?,?,?,?,?,?)
               ON CONFLICT(id) DO UPDATE SET embedding=excluded.embedding""",
            (rid, photo, r.kind, *r.box, blob, r.model),
        )
        old.discard(rid)
    db.executemany(
        """DELETE FROM regions WHERE id=? AND id NOT IN (SELECT region_id FROM labels)
           AND id NOT IN (SELECT region_id FROM rejections)
           AND COALESCE(cluster_id,'') NOT GLOB 'manual:*'""",
        ((rid,) for rid in old),
    )


@contextmanager
def write_snapshot(db: sqlite3.Connection) -> Iterator[None]:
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
        text = np.frombuffer(cached[0], dtype="<f4") if cached else analysis.text_vector(prompt)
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
                (tid, theme_score(text, np.frombuffer(b, "<f4")), pid, analysis.version, b)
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
    return db.execute("SELECT name,description FROM themes WHERE id=?", (tid,)).fetchone() == (
        name,
        description,
    )


def examples(db: sqlite3.Connection) -> list[tuple[str, str, str, bytes]]:
    return db.execute(
        """SELECT r.model,r.photo_id,l.name,r.embedding FROM regions r
           JOIN labels l ON l.region_id=r.id JOIN photos p ON p.id=r.photo_id
           WHERE p.available AND NOT p.excluded AND r.embedding IS NOT NULL AND r.model IN (?,?)
           ORDER BY r.id""",
        (PERSON_MODEL, CAT_MODEL),
    ).fetchall()


def suggestions(db: sqlite3.Connection) -> None:
    # Only use confirmed examples from *different* photos of the same kind and embedding model.
    anchors = examples(db)
    galleries: dict[str, list[tuple[str, str, Vector]]] = defaultdict(list)
    for model, pid, label, embedding in anchors:
        galleries[model].append((pid, label, np.frombuffer(embedding, "<f4")))
    with db:
        db.execute("""UPDATE regions SET suggested_name=NULL WHERE suggested_name IS NOT NULL
                      AND EXISTS(SELECT 1 FROM photos WHERE id=regions.photo_id AND available)
                      AND EXISTS(SELECT 1 FROM rejections WHERE region_id=regions.id
                                 AND name=regions.suggested_name COLLATE NOCASE)""")
    last = ""
    while True:
        batch = db.execute(
            """SELECT r.id,r.model,r.photo_id,r.embedding,r.suggested_name FROM regions r
               JOIN photos p ON p.id=r.photo_id WHERE r.id>? AND p.available AND NOT p.excluded
               AND r.model IN (?,?) AND r.embedding IS NOT NULL
               AND COALESCE(r.cluster_id,'') NOT GLOB 'manual:*'
               AND NOT EXISTS(SELECT 1 FROM labels WHERE region_id=r.id) ORDER BY r.id LIMIT 128""",
            (last, PERSON_MODEL, CAT_MODEL),
        ).fetchall()
        if not batch:
            break
        last = batch[-1][0]
        updates = []
        for rid, model, pid, blob, old in batch:
            name = candidate(galleries[model], model, pid, np.frombuffer(blob, "<f4"))
            if old != name:
                updates.append((name, rid, old, model, pid, blob))
        if not updates:
            continue
        with write_snapshot(db):
            # A concurrent rename, split or label edit queues a fresh pass. Never
            # publish guesses based on the superseded set of confirmations.
            if examples(db) != anchors:
                return
            db.executemany(
                """UPDATE regions SET suggested_name=CASE WHEN EXISTS(
                     SELECT 1 FROM rejections WHERE region_id=regions.id AND name=?1 COLLATE NOCASE)
                     THEN NULL ELSE ?1 END
                   WHERE id=?2 AND suggested_name IS ?3 AND model=?4 AND photo_id=?5
                     AND embedding=?6 AND COALESCE(cluster_id,'') NOT GLOB 'manual:*'
                     AND NOT EXISTS(SELECT 1 FROM labels WHERE region_id=regions.id)
                     AND EXISTS(SELECT 1 FROM photos WHERE id=regions.photo_id
                                AND available AND NOT excluded)""",
                updates,
            )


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
        floor = 0.80 if model == CAT_MODEL else 0.60
        if len(scores) >= 2 and scores[1] >= floor and scores[1] - runner >= 0.08:
            return display[key]
    return None


# Require stronger matches than for a name suggestion, which has confirmed anchors.
IDENTITIES = (("person", PERSON_MODEL, 128, 0.72), ("cat", CAT_MODEL, 512, 0.90))
SUBJECTS = """
    SELECT r.id,r.photo_id,r.embedding FROM regions r JOIN photos p ON p.id=r.photo_id
    WHERE p.available AND NOT p.excluded AND r.kind=? AND r.model=?
      AND typeof(r.embedding)='blob' AND length(r.embedding)=?
      AND (r.cluster_id IS NULL OR r.cluster_id GLOB 'auto:*') AND r.suggested_name IS NULL
      AND NOT EXISTS(SELECT 1 FROM labels WHERE region_id=r.id)
"""


def cluster_subjects(db: sqlite3.Connection) -> None:
    proposed: dict[str, tuple[str, str, bytes, str]] = {}
    for kind, model, dims, floor in IDENTITIES:
        rows = db.execute(SUBJECTS + " ORDER BY r.id", (kind, model, dims * 4)).fetchall()
        if len(rows) < 2:
            continue
        vectors = np.stack([np.frombuffer(blob, "<f4") for _, _, blob in rows])
        for members in identity_groups(vectors, [photo for _, photo, _ in rows], floor):
            group = "auto:" + hashlib.sha256(rows[members[0]][0].encode()).hexdigest()
            for i in members:
                rid, photo, blob = rows[i]
                proposed[rid] = (photo, model, blob, group)

    with write_snapshot(db):
        # Revalidate candidates, including their vectors. A concurrent edit can take a
        # member out of a group and leave a singleton, so only assign surviving groups.
        valid = []
        if proposed:
            for kind, model, dims, _ in IDENTITIES:
                for rid, photo, blob in db.execute(SUBJECTS, (kind, model, dims * 4)):
                    expected = proposed.get(rid)
                    if expected and expected[:3] == (photo, model, blob):
                        valid.append((rid, expected[3]))
        sizes = Counter(group for _, group in valid)
        stale = dict(db.execute("SELECT id,cluster_id FROM regions WHERE cluster_id GLOB 'auto:*'"))
        updates = []
        for rid, group in valid:
            if sizes[group] >= 2 and stale.pop(rid, None) != group:
                updates.append((group, rid))
        db.executemany(
            "UPDATE regions SET cluster_id=? WHERE id=?",
            chain(updates, ((None, rid) for rid in stale)),
        )


if __name__ == "__main__":
    try:
        run(Path(os.environ.get("DATA_DIR", "/data")))
    except (OSError, sqlite3.Error, ValueError) as exc:
        sys.exit(f"Analysis not completed: {exc}")
