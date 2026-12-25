CREATE TABLE IF NOT EXISTS config (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    timezone TEXT NOT NULL, cadence INTEGER NOT NULL, times TEXT NOT NULL,
    library_revision INTEGER NOT NULL DEFAULT 0, frame_revision INTEGER NOT NULL DEFAULT 0,
    cadence_unit TEXT NOT NULL DEFAULT 'days', hourly_anchor TEXT
);
INSERT OR IGNORE INTO config (id, timezone, cadence, times) VALUES (1, 'Europe/Lisbon', 1, '["04:00"]');

-- The ID is the original upload's SHA-256, independent of its display name.
CREATE TABLE IF NOT EXISTS photos (
    id TEXT PRIMARY KEY, filename TEXT, captured_at TEXT, width INTEGER NOT NULL, height INTEGER NOT NULL,
    date_source TEXT, date_override TEXT, -- Preserve the imported value when correcting the day.
    available INTEGER NOT NULL DEFAULT 1, excluded INTEGER NOT NULL DEFAULT 0,
    thumb TEXT NOT NULL, source TEXT NOT NULL, embedding BLOB, model TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS regions (
    id TEXT PRIMARY KEY, photo_id TEXT NOT NULL REFERENCES photos(id),
    kind TEXT NOT NULL CHECK (kind IN ('person','cat')),
    x REAL NOT NULL, y REAL NOT NULL, w REAL NOT NULL, h REAL NOT NULL,
    embedding BLOB, model TEXT NOT NULL DEFAULT '', suggested_name TEXT, cluster_id TEXT,
    cat_head TEXT, -- Display and framing rectangle. SQL NULL is pending; JSON null records a miss.
    manual_model TEXT, -- Recognition compatibility for a drawn box; NULL until attempted.
    manual_conflict INTEGER NOT NULL DEFAULT 0 -- Ambiguous ownership of an automatic box.
);
CREATE INDEX IF NOT EXISTS regions_by_photo ON regions (photo_id);
CREATE TABLE IF NOT EXISTS labels (
    region_id TEXT PRIMARY KEY REFERENCES regions(id), name TEXT NOT NULL COLLATE NOCASE
);
CREATE TABLE IF NOT EXISTS rejections (
    region_id TEXT NOT NULL REFERENCES regions(id), name TEXT NOT NULL COLLATE NOCASE,
    PRIMARY KEY (region_id,name)
);
CREATE TABLE IF NOT EXISTS subject_separations (
    region_id TEXT REFERENCES regions(id) ON DELETE CASCADE NOT NULL,
    decision TEXT NOT NULL, side INTEGER NOT NULL, PRIMARY KEY (region_id,decision)
);
CREATE TABLE IF NOT EXISTS subject_matches (
    region_id TEXT PRIMARY KEY REFERENCES regions(id) ON DELETE CASCADE,
    pair INTEGER NOT NULL, group_size INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS themes (
    id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE COLLATE NOCASE, description TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS theme_scores (
    photo_id TEXT NOT NULL REFERENCES photos(id), theme_id INTEGER NOT NULL REFERENCES themes(id),
    score REAL NOT NULL, PRIMARY KEY (photo_id,theme_id)
);
CREATE TABLE IF NOT EXISTS photo_themes (
    photo_id TEXT NOT NULL REFERENCES photos(id), name TEXT NOT NULL COLLATE NOCASE,
    enabled INTEGER NOT NULL, PRIMARY KEY (photo_id,name)
);
INSERT OR IGNORE INTO themes (name,description) VALUES
    ('Christmas','a Christmas celebration with a decorated tree, presents or a nativity scene'),
    ('Halloween','Halloween costumes and carved pumpkins at a party'),
    ('Carnival','a Carnaval parade with festive costumes, masks and confetti'),
    ('Easter','an Easter celebration with painted eggs, spring flowers or an Easter procession'),
    ('São João do Porto','glowing paper balloons rising into the night sky over Porto, São João street parties with colorful plastic martelinhos or lanterns by the Douro'),
    ('New Year''s','a New Year celebration with a midnight countdown, champagne and fireworks');

CREATE TABLE IF NOT EXISTS frames (
    id TEXT PRIMARY KEY, name TEXT NOT NULL, host TEXT NOT NULL, orientation TEXT NOT NULL,
    width INTEGER NOT NULL, height INTEGER NOT NULL, token TEXT NOT NULL UNIQUE,
    device_id TEXT, last_seen TEXT, battery INTEGER, next_wake TEXT NOT NULL,
    version TEXT, snapshot BLOB, smart_enhance INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS rules (
    id INTEGER PRIMARY KEY, title TEXT NOT NULL, kind TEXT NOT NULL, start TEXT, end TEXT,
    frame_ids TEXT NOT NULL, names TEXT NOT NULL, themes TEXT NOT NULL,
    priority INTEGER NOT NULL, cadence INTEGER, times TEXT, cadence_unit TEXT NOT NULL DEFAULT 'days'
);
-- Mutable upcoming picks vs immutable offers. Several transport receipts may refer to a single wake.
CREATE TABLE IF NOT EXISTS plans (
    frame_id TEXT PRIMARY KEY REFERENCES frames(id), slot TEXT NOT NULL,
    photo_id TEXT REFERENCES photos(id), reason TEXT NOT NULL, local_day TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS deliveries (
    frame_id TEXT NOT NULL REFERENCES frames(id), slot TEXT NOT NULL, pull_id TEXT NOT NULL,
    photo_id TEXT REFERENCES photos(id), offered_at TEXT NOT NULL, next_wake TEXT NOT NULL,
    confirmed INTEGER, filename TEXT UNIQUE, expires_at TEXT NOT NULL, reason TEXT NOT NULL,
    width INTEGER NOT NULL, height INTEGER NOT NULL, orientation TEXT NOT NULL,
    crop TEXT, immediate INTEGER NOT NULL DEFAULT 0, smart_enhance INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (frame_id,pull_id), UNIQUE (frame_id,slot)
);
CREATE TABLE IF NOT EXISTS receipts (
    frame_id TEXT NOT NULL, pull_id TEXT NOT NULL, slot TEXT NOT NULL,
    PRIMARY KEY (frame_id,pull_id), FOREIGN KEY (frame_id,slot) REFERENCES deliveries(frame_id,slot)
);
CREATE INDEX IF NOT EXISTS deliveries_expiry ON deliveries (expires_at) WHERE filename IS NOT NULL;
CREATE INDEX IF NOT EXISTS deliveries_recent ON deliveries (frame_id,offered_at DESC);
