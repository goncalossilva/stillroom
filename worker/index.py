"""Analyze available photos offline: python -m worker.index."""

import fcntl
import hashlib
import json
import os
import sqlite3
import sys
from collections import defaultdict
from collections.abc import Iterator
from contextlib import closing, contextmanager, suppress
from datetime import UTC, datetime
from io import BytesIO
from pathlib import Path
from string import ascii_lowercase, ascii_uppercase
from traceback import walk_tb

import numpy as np
from PIL import Image

from .inference import CAT_MODEL, PERSON_MODEL, Analyzer, Region, Vector, theme_score
from .library import connect
from .models import MODEL_DIR

ASCII_LOWER = str.maketrans(ascii_uppercase, ascii_lowercase)


def run(data: Path, *, model_dir: Path = MODEL_DIR) -> None:
    data = data.resolve(strict=True)
    with (data / "worker.lock").open("a") as lock, closing(connect(data)) as db:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        worker_tables(db)
        if not db.execute("SELECT 1 FROM photos WHERE available LIMIT 1").fetchone():
            return
        diagnostic("initialize")
        analysis = Analyzer(model_dir)
        analyzed = analyze_photos(db, analysis)
        analysis.release_image_models()
        diagnostic("score_themes", analyzed=analyzed)
        scored = score_themes(db, analysis)
        diagnostic("suggest_names", scores_updated=scored)
        suggestions(db)
        diagnostic("complete")
        print(json.dumps({"analyzed": analyzed, "scores_updated": scored}), flush=True)


def diagnostic(event: str, **fields: int | str | None) -> None:
    if os.environ.get("STILLROOM_DIAGNOSTICS") != "1":
        return
    entry = {"at": datetime.now(UTC).isoformat(timespec="seconds"), "event": event, **fields}
    path = Path(os.environ.get("DATA_DIR", "/data")) / "scan.jsonl"
    with suppress(OSError), path.open("a") as log:
        print(json.dumps(entry), file=log)


def worker_tables(db: sqlite3.Connection) -> None:
    db.execute("""
        CREATE TABLE IF NOT EXISTS worker_theme_text(
          id INTEGER PRIMARY KEY REFERENCES themes(id) ON DELETE CASCADE,
          prompt TEXT NOT NULL, model TEXT NOT NULL, embedding BLOB NOT NULL)
    """)


def analyze_photos(db: sqlite3.Connection, analysis: Analyzer) -> int:
    done = 0
    last = ""
    embedded = detected = False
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
            if not embedded:
                diagnostic("first_embedding")
                embedded = True
            embedding = analysis.image_vector(jpeg).tobytes()
            # Detection and identification did not change with the theme encoder.
            # Even an empty set of regions is a completed result for a known photo.
            regions = None
            if not previous_model:
                if not detected:
                    diagnostic("first_detection")
                    detected = True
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
           AND id NOT IN (SELECT region_id FROM rejections)""",
        ((rid,) for rid in old),
    )


@contextmanager
def write_snapshot(db: sqlite3.Connection) -> Iterator[None]:
    # Re-check the theme under a short writer lock; its text may change during inference.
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


def suggestions(db: sqlite3.Connection) -> None:
    # Only use confirmed examples from *different* photos of the same kind and embedding model.
    galleries: dict[str, list[tuple[str, str, Vector]]] = defaultdict(list)
    for model, pid, name, embedding in db.execute(
        """SELECT r.model,r.photo_id,l.name,r.embedding FROM regions r
           JOIN labels l ON l.region_id=r.id JOIN photos p ON p.id=r.photo_id
           WHERE p.available AND NOT p.excluded AND r.embedding IS NOT NULL AND r.model IN (?,?)""",
        (PERSON_MODEL, CAT_MODEL),
    ):
        galleries[model].append((pid, name, np.frombuffer(embedding, "<f4")))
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
                updates.append((name, rid))
        with db:
            db.executemany(
                """UPDATE regions SET suggested_name=CASE WHEN EXISTS(
                     SELECT 1 FROM rejections WHERE region_id=regions.id AND name=?1 COLLATE NOCASE)
                     THEN NULL ELSE ?1 END
                   WHERE id=?2 AND NOT EXISTS(SELECT 1 FROM labels WHERE region_id=regions.id)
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


if __name__ == "__main__":
    try:
        run(Path(os.environ.get("DATA_DIR", "/data")))
    except Exception as exc:
        # Only report code locations in our own modules. Exception text can contain paths.
        if os.environ.get("STILLROOM_DIAGNOSTICS") == "1":
            locations = {
                Path(frame.f_code.co_filename).stem: line
                for frame, line in walk_tb(exc.__traceback__)
                if Path(frame.f_code.co_filename).parent == Path(__file__).parent
            }
            diagnostic(
                "error", kind=type(exc).__name__, errno=getattr(exc, "errno", None), **locations
            )
        if isinstance(exc, OSError | sqlite3.Error | ValueError):
            sys.exit(f"Analysis not completed: {exc}")
        raise
