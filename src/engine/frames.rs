use std::path::Path;

use jiff::{SignedDuration, Timestamp};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Result, StoreResult, connect, message, protocol::photo_crop, transact};
use crate::timestamps::stamp;
use crate::{catalog, device};

pub(super) fn list(c: &Connection) -> StoreResult<Vec<Value>> {
    let mut query = c.prepare(
        "SELECT f.id,f.name,f.host,f.orientation,f.width,f.height,f.battery,f.last_seen,f.next_wake,
                p.photo_id,p.reason,f.version,f.snapshot IS NOT NULL
         FROM frames f JOIN plans p ON p.frame_id=f.id ORDER BY f.name,f.id",
    )?;
    let mut history = c.prepare(
        "SELECT CASE WHEN p.available THEN d.photo_id END, d.offered_at, d.confirmed, d.crop,
                d.immediate,d.width,d.height,d.orientation
         FROM deliveries d JOIN photos p ON p.id=d.photo_id
         WHERE d.rowid IN (SELECT rowid FROM deliveries WHERE frame_id=?1 AND photo_id IS NOT NULL
                         ORDER BY offered_at DESC,rowid DESC LIMIT 8)
            OR d.rowid = (SELECT rowid FROM deliveries WHERE frame_id=?1 AND photo_id IS NOT NULL AND confirmed=1
                        ORDER BY offered_at DESC,rowid DESC LIMIT 1)
         ORDER BY d.offered_at DESC,d.rowid DESC",
    )?;
    let mut frames = Vec::new();
    let mut rows = query.query([])?;
    while let Some(r) = rows.next()? {
        let id: String = r.get(0)?;
        let orientation: String = r.get(3)?;
        let (width, height) = (r.get(4)?, r.get(5)?);
        let photo: Option<String> = r.get(9)?;
        let crop = photo
            .as_deref()
            .map(|p| photo_crop(c, p, width, height, &orientation))
            .transpose()?;
        let history = history.query_map([&id], |entry| Ok(json!({
            "photo_id": entry.get::<_,Option<String>>(0)?, "offered_at": entry.get::<_,String>(1)?,
            "confirmed": entry.get::<_,Option<bool>>(2)?, "crop": catalog::read_json(entry, 3)?,
            "immediate": entry.get::<_,bool>(4)?, "width": entry.get::<_,u32>(5)?,
            "height": entry.get::<_,u32>(6)?, "orientation": entry.get::<_,String>(7)?
        })))?.collect::<rusqlite::Result<Vec<_>>>()?;
        frames.push(json!({
            "id": id, "name": r.get::<_,String>(1)?, "host": r.get::<_,String>(2)?,
            "orientation": orientation, "width": width, "height": height,
            "battery": r.get::<_,Option<u8>>(6)?, "last_seen": r.get::<_,Option<String>>(7)?, "next_wake":r.get::<_,String>(8)?,
            "version": r.get::<_,Option<String>>(11)?, "snapshot": r.get::<_,bool>(12)?,
            "preview": {"photo_id": photo, "reason": r.get::<_,String>(10)?, "crop": crop}, "history": history
        }));
    }
    Ok(frames)
}

pub fn snapshot(db: &Path, id: &str) -> Result<Vec<u8>> {
    connect(db)
        .and_then(|c| {
            c.query_row(
                "SELECT snapshot FROM frames WHERE id=? AND snapshot IS NOT NULL",
                [id],
                |row| row.get(0),
            )
        })
        .map_err(message)
}

pub(super) fn add(path: &Path, origin: &str, input: &Value) -> StoreResult<Value> {
    let host = catalog::text(input, "host", 128)?;
    let (name, orientation) = catalog::frame_details(input)?;
    let panel = device::probe(host)?;
    let snapshot = first_picture(path, &panel)?;
    let wake = stamp(Timestamp::now() + SignedDuration::from_mins(1));
    // Persist credentials before contacting the frame, so an interrupted request can be retried.
    let token: String = transact(path, |tx| {
        tx.execute(
            "INSERT INTO frames(id,name,host,orientation,width,height,token,next_wake) VALUES(?,?,?,?,?,?,?,?)
             ON CONFLICT(id) DO UPDATE SET host=excluded.host, name=excluded.name, width=excluded.width,
             height=excluded.height, orientation=excluded.orientation, next_wake=excluded.next_wake",
            params![panel.id,name,panel.host,orientation,panel.width,panel.height,Uuid::new_v4().simple().to_string(),wake],
        )?;
        save_status(tx, &panel, snapshot)?;
        let token = tx.query_row("SELECT token FROM frames WHERE id=?", [&panel.id], |r| {
            r.get(0)
        })?;
        tx.execute("DELETE FROM plans", [])?;
        Ok(token)
    })?;
    device::provision_verified(&panel.host, &panel.id, origin, &token, &wake)
        .map_err(|why| format!("Frame saved but not armed; wake it and add it again. {why}"))?;
    Ok(json!({"ok":true,"id":panel.id}))
}

pub(super) fn sync(path: &Path, input: &Value) -> StoreResult<Value> {
    let id = catalog::text(input, "id", 128)?;
    let host: String =
        connect(path)?.query_row("SELECT host FROM frames WHERE id=?", [id], |r| r.get(0))?;
    let panel = device::verified_panel(&host, id)?;
    let snapshot = first_picture(path, &panel)?;
    save_status(&connect(path)?, &panel, snapshot)?;
    Ok(json!({"ok":true}))
}

/// Fetch a small fallback only until the first confirmed Stillroom picture. Neither
/// opening the dashboard nor a scheduled wake makes a request back to the device.
fn first_picture(path: &Path, panel: &device::Panel) -> StoreResult<Option<Vec<u8>>> {
    let known: bool = connect(path)?.query_row(
        "SELECT EXISTS(SELECT 1 FROM frames WHERE id=?1 AND snapshot IS NOT NULL)
             OR EXISTS(SELECT 1 FROM deliveries WHERE frame_id=?1 AND confirmed=1 AND photo_id IS NOT NULL)",
        [&panel.id], |r| r.get(0),
    )?;
    Ok(if known {
        None
    } else {
        device::current_image(panel)
    })
}

fn save_status(
    c: &Connection,
    panel: &device::Panel,
    snapshot: Option<Vec<u8>>,
) -> StoreResult<()> {
    let updated = c.execute(
        "UPDATE frames SET last_seen=?,battery=COALESCE(?,battery),version=COALESCE(?,version),
          snapshot=CASE WHEN ?4 IS NOT NULL AND NOT EXISTS(
              SELECT 1 FROM deliveries WHERE frame_id=frames.id AND confirmed=1 AND photo_id IS NOT NULL
          ) THEN COALESCE(snapshot,?4) ELSE snapshot END WHERE id=?5 AND host=?6",
        params![stamp(Timestamp::now()), panel.battery, panel.version, snapshot, panel.id, panel.host],
    )?;
    if updated == 0 {
        return Err("The frame address changed. Open the frame again.".into());
    }
    Ok(())
}
