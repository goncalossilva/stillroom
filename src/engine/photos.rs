use std::io::ErrorKind;
use std::path::Path;

use serde_json::{Value, json};

use super::{Result, StoreResult, connect, message, protocol, transact};

/// Select across pages without fetching every photo's labels, previews and themes.
pub fn photo_ids(path: &Path) -> Result<Vec<String>> {
    connect(path)
        .and_then(|c| {
            c.prepare("SELECT id FROM photos WHERE available ORDER BY coalesce(date_override,captured_at) DESC, id")?
                .query_map([], |row| row.get(0))?
                .collect()
        })
        .map_err(message)
}

pub(super) fn delete(path: &Path, ids: &Value) -> StoreResult<Value> {
    let selected = ids
        .as_array()
        .filter(|ids| (1..=800).contains(&ids.len()))
        .ok_or("Select between 1 and 800 photos")?;
    let root = path.parent().ok_or("Invalid data path")?;
    let files = transact(path, |tx| {
        tx.execute_batch("CREATE TEMP TABLE deleting(id TEXT PRIMARY KEY)")?;
        let count = tx.execute(
            "INSERT INTO deleting SELECT id FROM photos WHERE available AND id IN
             (SELECT value FROM json_each(?) WHERE type='text')",
            [ids.to_string()],
        )?;
        if count != selected.len() {
            return Err("The selection changed. Select the photos again.".into());
        }
        let mut files = Vec::new();
        for id in selected {
            let id = id.as_str().ok_or("Invalid photo ID")?;
            if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("Invalid photo ID".into());
            }
            for dir in ["thumbs", "sources"] {
                files.push(root.join(dir).join(&id[..2]).join(format!("{id}.jpg")));
            }
        }
        let mut renders = tx.prepare(
            "SELECT filename FROM deliveries WHERE photo_id IN deleting AND filename IS NOT NULL",
        )?;
        for file in renders.query_map([], |r| r.get::<_, String>(0))? {
            let file = file?;
            if protocol::valid_file(&file) {
                files.push(root.join("renders").join(file));
            }
        }
        // Retain receipts and a content ID for delivery history, never a reusable image URL.
        tx.execute_batch(
            "DELETE FROM plans;
             UPDATE config SET library_revision=library_revision+1;
             DELETE FROM labels WHERE region_id IN (SELECT id FROM regions WHERE photo_id IN deleting);
             DELETE FROM rejections WHERE region_id IN (SELECT id FROM regions WHERE photo_id IN deleting);
             DELETE FROM regions WHERE photo_id IN deleting;
             DELETE FROM theme_scores WHERE photo_id IN deleting;
             DELETE FROM photo_themes WHERE photo_id IN deleting;
             UPDATE deliveries SET filename=NULL WHERE photo_id IN deleting;
             DELETE FROM photos WHERE id IN deleting AND id NOT IN
                (SELECT photo_id FROM deliveries WHERE photo_id IS NOT NULL);
             UPDATE photos SET available=0, excluded=0, filename=NULL, captured_at=NULL,
                date_source=NULL, date_override=NULL,
                width=0, height=0, source='', thumb='', embedding=NULL, model='' WHERE id IN deleting;",
        )?;
        Ok(files)
    })?;
    // The catalog deletion committed. Try every file even if one cannot be removed.
    let mut result = json!({"ok":true});
    for file in files {
        match std::fs::remove_file(file) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(_) => result["warning"] = json!("Some photo files could not be removed from disk."),
        }
    }
    Ok(result)
}
