//! A persisted household plan is shared by the dashboard and the device protocol.
use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};

use serde_json::{Value, json};
use uuid::Uuid;

use crate::timestamps::stamp;
use crate::{catalog, device, selection};

mod photos;
pub use photos::photo_ids;
mod protocol;
pub use protocol::{image, pull, signal};
#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, String>;
pub(crate) type StoreResult<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub fn init(path: &Path) -> Result<()> {
    init_catalog(path).map_err(message)
}

fn init_catalog(path: &Path) -> rusqlite::Result<()> {
    let mut c = connect(path)?;
    c.pragma_update(None, "journal_mode", "WAL")?;
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(include_str!("schema.sql"))?;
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

pub fn action(path: &Path, origin: &str, input: &Value) -> Result<Value> {
    match input["op"].as_str() {
        Some("discover") => return device::discover(),
        Some("frame_add") => return add_frame(path, origin, input),
        Some("photo_delete") => return photos::delete(path, &input["ids"]).map_err(message),
        _ => {}
    }
    transact(path, |tx| {
        catalog::mutate(tx, input)?;
        tx.execute("DELETE FROM plans", [])?;
        Ok(json!({"ok":true}))
    })
    .map_err(message)
}

pub fn edit_subject(path: &Path, input: &Value) -> Result<()> {
    transact(path, |tx| {
        catalog::subjects::edit(tx, input)?;
        tx.execute("DELETE FROM plans", [])?;
        Ok(())
    })
    .map_err(message)
}

fn add_frame(path: &Path, origin: &str, input: &Value) -> Result<Value> {
    let host = catalog::text(input, "host", 128)?;
    let (name, orientation) = catalog::frame_details(input)?;
    let panel = device::probe(host)?;
    let token = Uuid::new_v4().simple().to_string();
    let wake = stamp(Timestamp::now() + SignedDuration::from_mins(1));
    // Persist credentials before contacting the frame, so an interrupted request can be retried.
    let token: String = transact(path, |tx| {
        tx.execute(
            "INSERT INTO frames(id,name,host,orientation,width,height,token,next_wake) VALUES(?,?,?,?,?,?,?,?)
             ON CONFLICT(id) DO UPDATE SET host=excluded.host, name=excluded.name, width=excluded.width,
             height=excluded.height, orientation=excluded.orientation, next_wake=excluded.next_wake",
            params![panel.id,name,panel.host,orientation,panel.width,panel.height,token,wake],
        )?;
        let token = tx.query_row("SELECT token FROM frames WHERE id=?", [&panel.id], |r| r.get(0))?;
        tx.execute("DELETE FROM plans", [])?;
        Ok(token)
    }).map_err(message)?;
    device::provision_verified(&panel.host, &panel.id, origin, &token, &wake)
        .map_err(|why| format!("Frame saved but not armed; wake it and add it again. {why}"))?;
    Ok(json!({"ok":true,"id":panel.id}))
}

/// Scrolling and reviewing subjects should not take the planner's writer lock.
pub fn read_library(path: &Path, read: impl FnOnce(&Connection) -> Result<Value>) -> Result<Value> {
    let mut c = connect(path).map_err(message)?;
    let tx = c.transaction().map_err(message)?;
    read(&tx)
}

pub fn state_page(path: &Path, offset: usize) -> Result<Value> {
    transact(path, |tx| {
        selection::Planner::new(tx)?.ensure_plans(Timestamp::now())?;
        let mut state = catalog::library(tx, offset)?;
        state["frames"] = Value::Array(frame_list(tx)?);
        Ok(state)
    })
    .map_err(message)
}

fn frame_list(c: &Connection) -> rusqlite::Result<Vec<Value>> {
    let mut query = c.prepare(
        "SELECT f.id,f.name,f.host,f.orientation,f.width,f.height,f.battery,f.last_seen,f.next_wake,p.photo_id,p.reason
         FROM frames f JOIN plans p ON p.frame_id=f.id ORDER BY f.name,f.id"
    )?;
    let mut history = c.prepare(
        "SELECT CASE WHEN p.available THEN d.photo_id END, d.offered_at, d.confirmed
         FROM deliveries d JOIN photos p ON p.id=d.photo_id
         WHERE d.rowid IN (SELECT rowid FROM deliveries WHERE frame_id=?1 AND photo_id IS NOT NULL
                         ORDER BY offered_at DESC,rowid DESC LIMIT 8)
            OR d.rowid = (SELECT rowid FROM deliveries WHERE frame_id=?1 AND photo_id IS NOT NULL AND confirmed=1
                        ORDER BY offered_at DESC,rowid DESC LIMIT 1)
         ORDER BY d.offered_at DESC,d.rowid DESC"
    )?;
    query.query_map([], |r| {
        let id: String = r.get(0)?;
        let history = history.query_map([&id], |entry| Ok(json!({
            "photo_id": entry.get::<_,Option<String>>(0)?, "offered_at": entry.get::<_,String>(1)?,
            "confirmed": entry.get::<_,Option<bool>>(2)?
        })))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!({
            "id": id, "name": r.get::<_,String>(1)?, "host": r.get::<_,String>(2)?,
            "orientation": r.get::<_,String>(3)?, "width": r.get::<_,u32>(4)?, "height": r.get::<_,u32>(5)?,
            "battery": r.get::<_,Option<u8>>(6)?, "last_seen": r.get::<_,Option<String>>(7)?, "next_wake":r.get::<_,String>(8)?,
            "preview": {"photo_id": r.get::<_,Option<String>>(9)?, "reason": r.get::<_,String>(10)?}, "history": history
        }))
    })?.collect()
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
