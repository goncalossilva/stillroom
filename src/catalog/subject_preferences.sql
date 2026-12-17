CREATE TABLE IF NOT EXISTS subject_preferences (
    kind TEXT NOT NULL CHECK (kind IN ('person','cat')),
    name TEXT NOT NULL COLLATE NOCASE,
    preference TEXT NOT NULL CHECK (preference IN ('more_often','favorite')),
    PRIMARY KEY (kind,name)
);
CREATE INDEX IF NOT EXISTS labels_by_name ON labels (name);

-- A preference belongs to the confirmed subject, not a string that may be reused.
-- Whole-group renames restore the preference at the new name after updating labels.
CREATE TRIGGER IF NOT EXISTS forget_unlabeled_subject AFTER DELETE ON labels
BEGIN
    DELETE FROM subject_preferences
    WHERE name=OLD.name AND kind=(SELECT kind FROM regions WHERE id=OLD.region_id)
      AND NOT EXISTS (SELECT 1 FROM labels l JOIN regions r ON r.id=l.region_id
                      WHERE l.name=OLD.name AND r.kind=subject_preferences.kind);
END;
CREATE TRIGGER IF NOT EXISTS forget_relabeled_subject AFTER UPDATE OF name ON labels
WHEN OLD.name<>NEW.name COLLATE NOCASE
BEGIN
    DELETE FROM subject_preferences
    WHERE name=OLD.name AND kind=(SELECT kind FROM regions WHERE id=OLD.region_id)
      AND NOT EXISTS (SELECT 1 FROM labels l JOIN regions r ON r.id=l.region_id
                      WHERE l.name=OLD.name AND r.kind=subject_preferences.kind);
END;
