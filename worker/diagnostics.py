"""Temporary anonymous snapshot before the worker takes its first job."""

import json
import os
import sqlite3
from contextlib import closing
from datetime import UTC, datetime
from pathlib import Path

from PIL import Image

from .index import SavedRegion, saved_regions
from .inference import CAT_FACE_RETRY_EDGE, CAT_MODEL, Analyzer
from .models import MODEL_DIR, atomic_output

RECHECK = "2026_12_17_000000_recheck_faces_inside_cats"
QUEUES = ("worker_cat_faces", "worker_cat_refresh", "worker_people_refresh", "worker_face_rescan")
LIMIT = 8


def main() -> None:
    data = Path(os.environ.get("DATA_DIR", "/data")).resolve()
    try:
        report = snapshot(data, Analyzer(MODEL_DIR))
        payload = json.dumps(report, allow_nan=False)
    except Exception:
        # Never pass through parser, filesystem, database or inference errors.
        payload = json.dumps({"error": "snapshot_failed"})
    print(payload, flush=True)
    with atomic_output(data / "cat-face-report.json") as out:
        out.write(payload.encode())


def snapshot(data: Path, analysis: Analyzer) -> dict[str, object]:
    uri = (data / "stillroom.sqlite3").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(uri, uri=True)) as db:
        db.execute("PRAGMA query_only=ON")
        db.execute("BEGIN")
        tables = {r[0] for r in db.execute("SELECT name FROM sqlite_schema WHERE type='table'")}
        applied = (
            "migrations" in tables
            and db.execute("SELECT 1 FROM migrations WHERE migration=?", (RECHECK,)).fetchone()
            is not None
        )
        queues = {
            name: db.execute(f"SELECT count(*) FROM {name}").fetchone()[0]
            for name in QUEUES
            if name in tables
        }
        # Match the migration independently of queue membership. Include deferred cases
        # and count a face only once even when two automatic cats surround it.
        faces = db.execute(
            """
            SELECT p.id,p.source,p.available,p.excluded,p.model<>'',f.id
            FROM photos p JOIN regions f ON f.photo_id=p.id
            WHERE f.kind='person' AND f.id GLOB 'worker:*' AND f.model GLOB 'yunet*'
              AND EXISTS(SELECT 1 FROM regions c WHERE c.photo_id=p.id AND c.kind='cat'
                  AND c.id GLOB 'worker:*' AND c.model=? AND f.x>=c.x AND f.y>=c.y
                  AND f.x+f.w<=c.x+c.w AND f.y+f.h<=c.y+c.h)
            ORDER BY p.available DESC,p.excluded,p.model<>'' DESC,f.id LIMIT ?
        """,
            (CAT_MODEL, LIMIT + 1),
        ).fetchall()
        cases = []
        for pid, source, available, excluded, analyzed, rid in faces[:LIMIT]:
            pending = [
                name
                for name in queues
                if db.execute(f"SELECT 1 FROM {name} WHERE photo_id=?", (pid,)).fetchone()
            ]
            face = next(s for s in saved_regions(db, pid) if s.id == rid)
            case: dict[str, object] = {
                "pending": pending,
                "migration_eligible": bool(available and analyzed),
                "available": bool(available),
                "analyzed": bool(analyzed),
                "excluded": bool(excluded),
                "recognizable": face.evidence is not None,
                "label": bool(face.label),
                "pin": bool(face.pin),
                "rejection": face.rejections != "[]",
                "separation": face.separations != "[]",
            }
            if not available or excluded or not analyzed:
                case["decision"] = "deferred"
            else:
                case.update(check(analysis, face, source))
            cases.append(case)
    return {
        "at": datetime.now(UTC).isoformat(timespec="seconds"),
        "recheck_applied": applied,
        "queues": {q: queues.get(q) for q in QUEUES},
        "enclosed_faces": cases,
        "truncated": len(faces) > LIMIT,
    }


def check(analysis: Analyzer, face: SavedRegion, source: str) -> dict[str, object]:
    # Score even protected faces, but distinguish that hypothetical result from
    # what the worker would actually do if this photo were queued again.
    views: list[dict[str, object]] = []
    try:
        with Image.open(source) as image:
            cat = analysis._cat_face(image, face.region.box, views)
            result: dict[str, object] = {
                "decision": "protected" if face.reviewed else "would_remove" if cat else "keep",
                "source_cat": cat,
                "views": views,
            }
            if not cat and len(views) <= 2 and max(image.size) > CAT_FACE_RETRY_EDGE:
                # Independently compare the preview scale, not a production decision.
                image.thumbnail(
                    (CAT_FACE_RETRY_EDGE, CAT_FACE_RETRY_EDGE), Image.Resampling.LANCZOS
                )
                comparison: list[dict[str, object]] = []
                analysis._cat_face(image, face.region.box, comparison)
                result["comparison_512"] = comparison
            return result
    except FileNotFoundError:
        return {"decision": "missing_model" if Path(source).is_file() else "missing_source"}
    except Exception:
        return {"decision": "check_failed"}


if __name__ == "__main__":
    main()
