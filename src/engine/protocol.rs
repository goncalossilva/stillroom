use std::path::{Path, PathBuf};

use jiff::{SignedDuration, Timestamp};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Result, StoreResult, connect, derived, message};
use crate::device;
use crate::selection::Planner;
use crate::timestamps::{parse, stamp};

pub fn pull(
    db: &Path,
    origin: &str,
    token: &str,
    device_id: &str,
    pull_id: &str,
    cron_time: Option<&str>,
    battery: Option<u8>,
) -> Result<Value> {
    if device_id.is_empty() || device_id.len() > 255 || pull_id.is_empty() || pull_id.len() > 255 {
        return Err("Invalid device request".into());
    }
    let (filename, next) =
        record_pull(db, token, device_id, pull_id, cron_time, battery).map_err(message)?;
    Ok(match filename {
        Some(file) => {
            json!({"status":200,"type":"SHOW","message":"Household selection","data":{"next_cron_time":next,"image_url":format!("{origin}/eink_images/{file}")}})
        }
        None => {
            json!({"status":204,"message":"Keep the current picture","data":{"next_cron_time":next}})
        }
    })
}

fn record_pull(
    db: &Path,
    token: &str,
    device_id: &str,
    pull_id: &str,
    cron_time: Option<&str>,
    battery: Option<u8>,
) -> StoreResult<(Option<String>, String)> {
    let now = Timestamp::now();
    let mut c = connect(db)?;
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (frame, scheduled, width, height, orientation): (String, String, u32, u32, String) = tx
        .query_row(
            "SELECT id,next_wake,width,height,orientation FROM frames
         WHERE token=? AND (device_id IS NULL OR device_id=?)",
            params![token, device_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?
        .ok_or("Unknown frame")?;
    tx.execute(
        "UPDATE frames SET device_id=?,last_seen=?,battery=COALESCE(?,battery) WHERE id=?",
        params![device_id, stamp(now), battery.filter(|b| *b <= 100), frame],
    )?;
    // The device may retry with a new UUID for the same cron_time, or reuse its original UUID.
    let prior: Option<String> = tx
        .query_row(
            "SELECT slot FROM receipts WHERE frame_id=? AND pull_id=?",
            params![frame, pull_id],
            |r| r.get(0),
        )
        .optional()?;
    let slot = if let Some(s) = prior {
        s
    } else if let Some(s) = cron_time {
        stamp(parse(s)?)
    } else {
        scheduled.clone()
    };
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM deliveries WHERE frame_id=? AND slot=?)",
        params![frame, slot],
        |r| r.get(0),
    )?;
    if !exists {
        let planned = parse(&scheduled)?;
        let mut planner = Planner::new(&tx)?;
        planner.ensure_plans(now)?;
        let (photo, reason): (Option<String>, String) = tx.query_row(
            "SELECT photo_id,reason FROM plans WHERE frame_id=?",
            [&frame],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let next = planner.next(&frame, now.max(planned))?;
        let suffix = if orientation == "landscape" { 'L' } else { 'P' };
        let filename = photo
            .as_ref()
            .map(|_| format!("{}_{suffix}.jpg", Uuid::new_v4().simple()));
        tx.execute(
            "INSERT INTO deliveries(frame_id,slot,pull_id,photo_id,offered_at,next_wake,filename,
             expires_at,reason,width,height,orientation) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
            params![
                frame,
                slot,
                pull_id,
                photo,
                stamp(now),
                stamp(next),
                filename,
                stamp(next + SignedDuration::from_hours(24)),
                reason,
                width,
                height,
                orientation
            ],
        )?;
        tx.execute("DELETE FROM plans WHERE frame_id=?", [&frame])?;
        tx.execute(
            "UPDATE frames SET next_wake=? WHERE id=?",
            params![stamp(next), frame],
        )?;
    }
    tx.execute(
        "INSERT OR IGNORE INTO receipts(frame_id,pull_id,slot) VALUES(?,?,?)",
        params![frame, pull_id, slot],
    )?;
    let (filename, next): (Option<String>, String) = tx.query_row(
        "SELECT CASE WHEN p.available AND NOT p.excluded AND d.expires_at>? THEN d.filename END,d.next_wake
         FROM deliveries d LEFT JOIN photos p ON p.id=d.photo_id WHERE d.frame_id=? AND d.slot=?",
        params![stamp(now),frame,slot], |r| Ok((r.get(0)?,r.get(1)?)),
    )?;
    let next = if parse(&next)? > now {
        next
    } else {
        stamp(Planner::new(&tx)?.next(&frame, now)?)
    };
    tx.commit()?;
    let _ = prune(db, &c, now);
    Ok((filename, next))
}

pub fn signal(db: &Path, token: &str, pull_id: &str, success: bool) -> Result<Value> {
    let c = connect(db).map_err(message)?;
    let n = c.execute(
        "UPDATE deliveries SET confirmed=CASE WHEN confirmed=1 THEN 1 ELSE ? END WHERE (frame_id,slot) IN
         (SELECT r.frame_id,r.slot FROM receipts r JOIN frames f ON r.frame_id=f.id WHERE f.token=? AND r.pull_id=?)",
        params![success,token,pull_id],
    ).map_err(message)?;
    if n == 0 {
        return Err("Unknown receipt".into());
    }
    Ok(json!({"status":200,"message":"Feedback recorded"}))
}

pub fn image(db: &Path, filename: &str) -> Result<PathBuf> {
    if !valid_file(filename) {
        return Err("Unknown image".into());
    }
    render_image(db, filename).map_err(message)
}

fn render_image(db: &Path, filename: &str) -> StoreResult<PathBuf> {
    let c = connect(db)?;
    let (source, width, height, orientation): (String, u32, u32, String) = c.query_row(
        "SELECT p.source,d.width,d.height,d.orientation FROM deliveries d JOIN photos p ON d.photo_id=p.id
         WHERE d.filename=? AND d.expires_at>? AND p.available AND NOT p.excluded",
        params![filename,stamp(Timestamp::now())],|r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
    ).optional()?.ok_or("Unknown image")?;
    let out = db
        .parent()
        .ok_or("Invalid data path")?
        .join("renders")
        .join(filename);
    device::render(
        &derived(db, "sources", &source)?,
        &out,
        width,
        height,
        &orientation,
    )?;
    Ok(out)
}
pub(super) fn valid_file(file: &str) -> bool {
    file.len() == 38
        && (file.ends_with("_P.jpg") || file.ends_with("_L.jpg"))
        && file.as_bytes()[..32].iter().all(u8::is_ascii_hexdigit)
}
fn prune(db: &Path, c: &Connection, now: Timestamp) -> StoreResult<()> {
    let root = db.parent().ok_or("Invalid data path")?.join("renders");
    let mut q = c.prepare(
        "SELECT filename FROM deliveries WHERE filename IS NOT NULL AND expires_at<=? LIMIT 64",
    )?;
    let files = q
        .query_map([stamp(now)], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for f in files {
        if valid_file(&f) {
            match std::fs::remove_file(root.join(&f)) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        c.execute("UPDATE deliveries SET filename=NULL WHERE filename=?", [f])?;
    }
    Ok(())
}
