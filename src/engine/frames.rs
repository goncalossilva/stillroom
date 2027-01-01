use std::path::Path;
use std::sync::Mutex;

use jiff::{SignedDuration, Timestamp};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Result, StoreResult, connect, derived, message, protocol::photo_crop, transact};
use crate::selection::Planner;
use crate::timestamps::stamp;
use crate::{catalog, device};

pub(super) fn list(c: &Connection, planner: &mut Planner<'_>) -> StoreResult<Vec<Value>> {
    // Registrations are updated in place. Link to the registration, not its serial,
    // current IP address or position in the alphabetical list.
    let mut query = c.prepare(
        "SELECT f.id,f.name,f.host,f.orientation,f.width,f.height,f.battery,f.last_seen,f.next_wake,
                p.photo_id,p.reason,f.version,f.snapshot IS NOT NULL,f.rowid,f.smart_enhance,p.local_day
         FROM frames f JOIN plans p ON p.frame_id=f.id ORDER BY f.name,f.id",
    )?;
    let mut history = c.prepare(
        "SELECT CASE WHEN p.available THEN d.photo_id END, d.offered_at, d.confirmed, d.crop,
                d.immediate,d.width,d.height,d.orientation,d.smart_enhance,
                CASE WHEN p.available AND d.confirmed=1 THEN d.reason END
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
        let day: String = r.get(15)?;
        let rule_id = planner.rule_id(&id, day.parse()?)?;
        let crop = photo
            .as_deref()
            .map(|p| photo_crop(c, p, width, height, &orientation))
            .transpose()?;
        let history = history.query_map([&id], |entry| Ok(json!({
            "photo_id": entry.get::<_,Option<String>>(0)?, "offered_at": entry.get::<_,String>(1)?,
            "confirmed": entry.get::<_,Option<bool>>(2)?, "crop": catalog::read_json(entry, 3)?,
            "immediate": entry.get::<_,bool>(4)?, "width": entry.get::<_,u32>(5)?,
            "height": entry.get::<_,u32>(6)?, "orientation": entry.get::<_,String>(7)?,
            "smart_enhance": entry.get::<_,bool>(8)?, "reason": entry.get::<_,Option<String>>(9)?
        })))?.collect::<rusqlite::Result<Vec<_>>>()?;
        frames.push(json!({
            "id": id, "name": r.get::<_,String>(1)?, "host": r.get::<_,String>(2)?,
            "orientation": orientation, "width": width, "height": height,
            "battery": r.get::<_,Option<u8>>(6)?, "last_seen": r.get::<_,Option<String>>(7)?, "next_wake":r.get::<_,String>(8)?,
            "version": r.get::<_,Option<String>>(11)?, "snapshot": r.get::<_,bool>(12)?,
            "link_id": r.get::<_,i64>(13)?, "smart_enhance": r.get::<_,bool>(14)?,
            "preview": {"photo_id": photo, "reason": r.get::<_,String>(10)?, "crop": crop, "rule_id": rule_id}, "history": history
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
    let (name, orientation, smart_enhance) = catalog::frame_details(input)?;
    let panel = device::probe(host)?;
    let snapshot = first_picture(path, &panel)?;
    // Two tabs must not program competing wakes while the database is unlocked.
    static REGISTERING: Mutex<()> = Mutex::new(());
    let _registration = REGISTERING
        .try_lock()
        .map_err(|_| "A frame is already being registered. Try again shortly.")?;
    let wake = stamp(Timestamp::now() + SignedDuration::from_mins(1));
    // Persist credentials before contacting the frame, so an interrupted request can be retried.
    let (token, prior_wake): (String, String) = transact(path, |tx| {
        let saved = tx.query_row(
            "INSERT INTO frames(id,name,host,orientation,width,height,token,next_wake,smart_enhance)
             VALUES(?,?,?,?,?,?,?,?,COALESCE(?9,0))
             ON CONFLICT(id) DO UPDATE SET host=excluded.host, name=excluded.name, width=excluded.width,
             height=excluded.height, orientation=excluded.orientation,
             smart_enhance=COALESCE(?9,frames.smart_enhance)
             RETURNING token,next_wake",
            params![panel.id,name,panel.host,orientation,panel.width,panel.height,Uuid::new_v4().simple().to_string(),wake,smart_enhance],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        save_status(tx, &panel, snapshot)?;
        tx.execute("DELETE FROM plans", [])?;
        Ok(saved)
    })?;
    device::provision_verified(&panel.host, &panel.id, origin, &token, &wake)
        .map_err(|why| format!("Frame saved but not armed; wake it and add it again. {why}"))?;
    // Keep an existing schedule until the device accepts its replacement. A pull
    // during provisioning may already have advanced the frame to its next slot.
    if prior_wake != wake {
        transact(path, |tx| {
            let changed = tx.execute(
                "UPDATE frames SET next_wake=? WHERE id=? AND next_wake=?",
                params![wake, panel.id, prior_wake],
            )?;
            if changed != 0 {
                // Previews opened during provisioning used the old wake order.
                tx.execute("DELETE FROM plans", [])?;
            }
            Ok(())
        })?;
    }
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

pub(super) fn show(path: &Path, input: &Value) -> StoreResult<Value> {
    // Two tabs must not send competing uploads to the same gallery file.
    static SENDING: Mutex<()> = Mutex::new(());
    let _sending = SENDING
        .try_lock()
        .map_err(|_| "A photo is already being sent. Try again shortly.")?;
    let id = catalog::text(input, "id", 128)?;
    let photo = catalog::text(input, "photo_id", 128)?;
    let pick = transact(path, |tx| preview(tx, id, photo, input))?;
    let temporary = tempfile::tempdir()?;
    let filename = if pick.orientation == "portrait" {
        "photo_P.jpg"
    } else {
        "photo_L.jpg"
    };
    let out = temporary.path().join(filename);
    device::render(
        &derived(path, "sources", &pick.source)?,
        &out,
        pick.width,
        pick.height,
        &pick.orientation,
        pick.crop,
        pick.smart_enhance,
    )?;
    let panel = device::verified_panel(&pick.host, id)?;
    // Rendering and probing take time. Recheck the reviewed proposal immediately
    // before upload, without holding SQLite's writer lock during network I/O.
    let current = transact(path, |tx| preview(tx, id, photo, input))?;
    if current.host != pick.host || (current.width, current.height) != (pick.width, pick.height) {
        return Err(CHANGED.into());
    }
    device::show_now(&panel, &out)?;
    transact(path, |tx| {
        // An accepted upload counts for rotation, not as a display acknowledgement.
        // Give it a distinct slot without moving the next scheduled wake or any receipt.
        let slot = format!("now:{}", Uuid::new_v4().simple());
        tx.execute(
            "INSERT INTO deliveries(frame_id,slot,pull_id,photo_id,offered_at,next_wake,expires_at,
                reason,width,height,orientation,crop,immediate,smart_enhance)
             VALUES(?1,?2,?2,?3,?4,?5,?4,?6,?7,?8,?9,?10,1,?11)",
            params![
                id,
                slot,
                photo,
                stamp(Timestamp::now()),
                input["next_wake"].as_str(),
                current.reason,
                pick.width,
                pick.height,
                pick.orientation,
                json!(pick.crop).to_string(),
                pick.smart_enhance
            ],
        )?;
        save_status(tx, &panel, None)?;
        tx.execute("DELETE FROM plans WHERE frame_id=?", [id])?;
        Ok(())
    })
    .map_err(|_| "The frame accepted the photo, but Stillroom could not save the delivery.")?;
    Ok(json!({"ok":true}))
}

pub const CHANGED: &str = "This preview changed. Check the next pick before sending.";

struct Preview {
    host: String,
    width: u32,
    height: u32,
    orientation: String,
    source: String,
    reason: String,
    crop: device::CropRect,
    smart_enhance: bool,
}

fn preview(c: &Connection, id: &str, photo: &str, input: &Value) -> StoreResult<Preview> {
    let smart_enhance = catalog::optional_boolean(input, "smart_enhance")
        .map_err(|_| CHANGED)?
        .unwrap_or(false);
    Planner::new(c)?.ensure_plans(Timestamp::now())?;
    let mut query = c.prepare(
        "SELECT f.host,f.width,f.height,f.orientation,p.source,plan.reason
         FROM frames f JOIN plans plan ON plan.frame_id=f.id JOIN photos p ON p.id=plan.photo_id
         WHERE f.id=? AND p.id=? AND f.next_wake=? AND f.orientation=? AND f.smart_enhance=?
           AND p.available AND NOT p.excluded",
    )?;
    let mut rows = query.query(params![
        id,
        photo,
        input["next_wake"].as_str(),
        input["orientation"].as_str(),
        smart_enhance
    ])?;
    let row = rows.next()?.ok_or(CHANGED)?;
    let (width, height, orientation): (_, _, String) = (row.get(1)?, row.get(2)?, row.get(3)?);
    let crop = photo_crop(c, photo, width, height, &orientation)?;
    // Browsers round-trip JSON numbers, not the original decimal representation.
    for (field, value) in [("x", crop.x), ("y", crop.y), ("w", crop.w), ("h", crop.h)] {
        if input["crop"][field]
            .as_f64()
            .is_none_or(|v| (v - value).abs() > 1e-9)
        {
            return Err(CHANGED.into());
        }
    }
    Ok(Preview {
        host: row.get(0)?,
        width,
        height,
        orientation,
        source: row.get(4)?,
        reason: row.get(5)?,
        crop,
        smart_enhance,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn show_now_accepts_legacy_previews_only_with_enhancement_off() -> StoreResult<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(crate::catalog::SCHEMA)?;
        let wake = stamp(Timestamp::now());
        c.execute(
            "INSERT INTO frames(id,name,host,orientation,width,height,token,next_wake)
             VALUES('hall','Hall','offline','portrait',10,20,'token',?)",
            [&wake],
        )?;
        c.execute(
            "INSERT INTO photos(id,width,height,source,thumb) VALUES('photo',10,20,'source','thumb')",
            [],
        )?;
        let mut input =
            json!({"next_wake":wake, "orientation":"portrait", "crop":{"x":0,"y":0,"w":1,"h":1}});
        let check = |input: &Value| preview(&c, "hall", "photo", input);
        assert!(!check(&input)?.smart_enhance);
        c.execute("UPDATE frames SET smart_enhance=1", [])?;
        assert!(matches!(check(&input), Err(e) if e.to_string() == CHANGED));
        input["smart_enhance"] = json!(true);
        assert!(check(&input)?.smart_enhance);
        Ok(())
    }
}
