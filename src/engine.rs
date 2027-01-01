//! A persisted household plan is shared by the dashboard and the device protocol.
use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::Timestamp;
use rusqlite::{Connection, Transaction, TransactionBehavior};
use serde_json::{Value, json};

use crate::{calendar, catalog, device, selection};

mod frames;
pub use frames::{CHANGED as PREVIEW_CHANGED, snapshot};
mod photos;
pub use photos::photo_ids;
mod previews;
pub(crate) use previews::{Preview, PreviewCache};
mod protocol;
pub use protocol::{INVALID_REQUEST, UNKNOWN_FRAME, UNKNOWN_RECEIPT, image, pull, signal};
#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, String>;
pub(crate) type StoreResult<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub fn init(path: &Path) -> Result<()> {
    connect(path)
        .and_then(|mut c| init_catalog(&mut c))
        .map_err(message)
}

// Both the worker and the dashboard can change the crop used to rank household picks.
// A recorded cat-head miss (JSON null) leaves the crop unchanged.
pub(crate) const PLAN_TRIGGERS: &[&str] = &[
    "CREATE TRIGGER IF NOT EXISTS invalidate_region_insert AFTER INSERT ON regions
     WHEN EXISTS(SELECT 1 FROM plans) BEGIN DELETE FROM plans; END",
    "CREATE TRIGGER IF NOT EXISTS invalidate_region_delete AFTER DELETE ON regions
     WHEN EXISTS(SELECT 1 FROM plans) BEGIN DELETE FROM plans; END",
    "CREATE TRIGGER IF NOT EXISTS invalidate_crop AFTER UPDATE OF x,y,w,h,model,cat_head ON regions
     WHEN (OLD.x,OLD.y,OLD.w,OLD.h,OLD.model GLOB 'yunet*',nullif(OLD.cat_head,'null')) IS NOT
          (NEW.x,NEW.y,NEW.w,NEW.h,NEW.model GLOB 'yunet*',nullif(NEW.cat_head,'null'))
     BEGIN DELETE FROM plans; END",
    // A worker pass can add or withdraw a name, or make another photo support it.
    "CREATE TRIGGER IF NOT EXISTS invalidate_suggestion AFTER UPDATE OF suggested_name,model,embedding ON regions
     WHEN (OLD.suggested_name,OLD.model,OLD.embedding IS NULL) IS NOT
          (NEW.suggested_name,NEW.model,NEW.embedding IS NULL)
     BEGIN DELETE FROM plans; END",
    // An exact reupload can improve a date without queuing another analysis job.
    "CREATE TRIGGER IF NOT EXISTS notify_import_date AFTER UPDATE OF captured_at,date_source ON photos
     WHEN NEW.available AND (NEW.captured_at,NEW.date_source) IS NOT (OLD.captured_at,OLD.date_source)
     BEGIN DELETE FROM plans; UPDATE config SET library_revision=library_revision+1; END",
    "CREATE TRIGGER IF NOT EXISTS invalidate_orientation AFTER UPDATE OF orientation ON frames
     WHEN OLD.orientation<>NEW.orientation BEGIN DELETE FROM plans; END",
    // Pending offers count in rotation. A failure removes one, a successful retry restores it.
    "CREATE TRIGGER IF NOT EXISTS invalidate_rotation AFTER UPDATE OF confirmed ON deliveries
     WHEN NEW.photo_id IS NOT NULL AND (OLD.confirmed IS 0)<>(NEW.confirmed IS 0)
     BEGIN DELETE FROM plans; END",
];

pub(crate) fn init_catalog(c: &mut Connection) -> rusqlite::Result<()> {
    c.pragma_update(None, "journal_mode", "WAL")?;
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(catalog::SCHEMA)?;
    for &trigger in PLAN_TRIGGERS {
        tx.execute_batch(trigger)?;
    }
    // Any change to eligibility invalidates future *previews*, not an already offered slot.
    for (table, events) in [
        (
            "photos",
            &["INSERT", "UPDATE OF available,excluded,embedding,model"][..],
        ),
        ("theme_scores", &["INSERT", "UPDATE", "DELETE"]),
        ("labels", &["INSERT", "UPDATE", "DELETE"]),
        ("photo_themes", &["INSERT", "UPDATE", "DELETE"]),
    ] {
        for (i, event) in events.iter().enumerate() {
            tx.execute_batch(&format!("CREATE TRIGGER IF NOT EXISTS invalidate_{table}_{i} AFTER {event} ON {table} WHEN EXISTS(SELECT 1 FROM plans) BEGIN DELETE FROM plans; END;"))?;
        }
    }
    tx.commit()
}

pub(crate) fn init_subject_preferences(path: &Path) -> Result<()> {
    transact(path, |tx| {
        tx.execute_batch(catalog::SUBJECT_PREFERENCES_SCHEMA)?;
        Ok(())
    })
    .map_err(message)
}

pub(crate) fn refresh_explanations(path: &Path) -> Result<()> {
    transact(path, |tx| selection::refresh_explanations(tx)).map_err(message)
}

pub fn action(path: &Path, origin: &str, input: &Value) -> Result<Value> {
    match input["op"].as_str() {
        Some("discover") => return device::discover(),
        Some("frame_add") => return frames::add(path, origin, input).map_err(message),
        Some("frame_sync") => return frames::sync(path, input).map_err(message),
        Some("frame_show") => return frames::show(path, input).map_err(message),
        Some("photo_delete") => return photos::delete(path, &input["ids"]).map_err(message),
        _ => {}
    }
    transact(path, |tx| {
        catalog::mutate(tx, input)?;
        Ok(json!({"ok":true}))
    })
    .map_err(message)
}

pub fn edit_subject(path: &Path, input: &Value) -> Result<bool> {
    transact(path, |tx| catalog::subjects::edit(tx, input)).map_err(message)
}

/// Scrolling and reviewing subjects should not take the planner's writer lock.
pub fn read_library(path: &Path, read: impl FnOnce(&Connection) -> Result<Value>) -> Result<Value> {
    let mut c = connect(path).map_err(message)?;
    let tx = c.transaction().map_err(message)?;
    read(&tx)
}

pub fn state_page(path: &Path, offset: usize) -> Result<Value> {
    transact(path, |tx| state_page_at(tx, offset, Timestamp::now())).map_err(message)
}

fn state_page_at(c: &Connection, offset: usize, now: Timestamp) -> StoreResult<Value> {
    let mut planner = selection::Planner::new(c)?;
    planner.ensure_plans(now)?;
    let today = planner.local_date(now);
    let mut state = catalog::library(c, offset)?;
    state["today"] = json!(today.to_string());
    state["calculated"] = json!(calendar::calculated_dates(today.year()));
    state["frames"] = Value::Array(frames::list(c, &mut planner)?);
    Ok(state)
}

pub fn thumb(path: &Path, id: &str) -> Result<PathBuf> {
    thumb_path(path, id).map_err(message)
}

fn thumb_path(path: &Path, id: &str) -> StoreResult<PathBuf> {
    let c = connect(path)?;
    let p: String = c.query_row(
        "SELECT thumb FROM photos WHERE id=? AND available",
        [id],
        |r| r.get(0),
    )?;
    derived(path, "thumbs", &p)
}

fn derived(db: &Path, folder: &str, file: &str) -> StoreResult<PathBuf> {
    let root = db
        .parent()
        .ok_or("Invalid data path")?
        .join(folder)
        .canonicalize()?;
    let file = Path::new(file).canonicalize()?;
    if file.starts_with(root) && file.is_file() {
        Ok(file)
    } else {
        Err("Invalid photo derivative".into())
    }
}

fn connect(path: &Path) -> rusqlite::Result<Connection> {
    let c = Connection::open(path)?;
    c.busy_timeout(Duration::from_secs(10))?;
    c.pragma_update(None, "foreign_keys", true)?;
    Ok(c)
}

fn transact<T>(
    path: &Path,
    work: impl FnOnce(&Transaction<'_>) -> StoreResult<T>,
) -> StoreResult<T> {
    let mut c = connect(path)?;
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let result = work(&tx)?;
    tx.commit()?;
    Ok(result)
}

fn message(error: impl std::fmt::Display) -> String {
    error.to_string()
}
