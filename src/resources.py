"""Embed shared SQL without maintaining a second copy of the worker schema."""

import json
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent


def sql(path: str) -> str:
    return (ROOT / path).read_text(encoding="utf-8")


members = sql("src/catalog/members.sql")
classified = sql("src/classified_regions.sql")
preferences = sql("src/catalog/subject_preferences.sql")
queries = {
    "SCHEMA": sql("src/schema.sql") + classified + preferences,
    "CLASSIFIED_REGIONS": classified,
    "SUBJECT_PREFERENCES_SCHEMA": preferences,
    "REMOVE_REDUNDANT_BODIES": sql("worker/remove_redundant_bodies.sql"),
    "MEMBERS": members,
    "CROP_REGIONS": members + """
        SELECT r.photo_id,coalesce(r.label,r.suggestion) AS name,r.label IS NOT NULL AS tagged,
               r.x,r.y,r.w,r.h,r.kind='cat' AS cat,r.face,r.cat_head,r.id,r.kind
        FROM detections r WHERE NOT r.background""",
}
source = "namespace stillroom\n\n"
for name, query in queries.items():
    literal = json.dumps(query, ensure_ascii=False).replace("$", "$$")
    source += f"priv const {name}: str = {literal}\n"
(HERE / "resources.blood").write_text(source, encoding="utf-8")
