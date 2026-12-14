"""Create isolated worker test catalogs with the server's actual schema and constraints."""

import sqlite3
from pathlib import Path

FIXTURES = Path(__file__).parent / "fixtures"
SCHEMA = Path(__file__).resolve().parents[2] / "src" / "schema.sql"


def test_catalog(db: sqlite3.Connection) -> None:
    db.execute("PRAGMA foreign_keys=ON")
    db.execute("PRAGMA journal_mode=WAL")
    db.executescript(SCHEMA.read_text())
    db.executescript(SCHEMA.with_name("classified_regions.sql").read_text())
