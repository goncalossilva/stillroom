use std::path::{Path, PathBuf};

use jiff::{SignedDuration, Timestamp};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Result, StoreResult, connect, derived, message};
use crate::selection::Planner;
use crate::timestamps::{parse, stamp};
use crate::{catalog, device};

pub const INVALID_REQUEST: &str = "Invalid device request";
pub const UNKNOWN_FRAME: &str = "Unknown frame";
pub const UNKNOWN_RECEIPT: &str = "Unknown receipt";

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
        return Err(INVALID_REQUEST.into());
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
    let (frame, scheduled, width, height, orientation, smart_enhance) = tx
        .query_row(
            "SELECT id,next_wake,width,height,orientation,smart_enhance FROM frames
             WHERE token=? AND (device_id IS NULL OR device_id=?)",
            params![token, device_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, u32>(2)?,
                    r.get::<_, u32>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, bool>(5)?,
                ))
            },
        )
        .optional()?
        .ok_or(UNKNOWN_FRAME)?;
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
        // Freeze the rendition at offer time. Subject and frame edits must not change
        // the delivery between the pull, the JPEG download and display history.
        let crop = photo
            .as_deref()
            .map(|id| photo_crop(&tx, id, width, height, &orientation))
            .transpose()?;
        tx.execute(
            "INSERT INTO deliveries(frame_id,slot,pull_id,photo_id,offered_at,next_wake,filename,
             expires_at,reason,width,height,orientation,crop,smart_enhance) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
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
                orientation,
                crop.map(|rect| json!(rect).to_string()),
                smart_enhance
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
        "SELECT CASE WHEN p.available AND NOT p.excluded AND d.expires_at>? THEN d.filename END,f.next_wake
         FROM deliveries d JOIN frames f ON f.id=d.frame_id LEFT JOIN photos p ON p.id=d.photo_id
         WHERE d.frame_id=? AND d.slot=?",
        params![stamp(now),frame,slot], |r| Ok((r.get(0)?,r.get(1)?)),
    )?;
    let next = if parse(&next)? > now {
        next
    } else {
        // A retry can outlive the original next wake. Report the same replacement
        // on the dashboard as on the wire, without issuing a second offer.
        let next = stamp(Planner::new(&tx)?.next(&frame, now)?);
        tx.execute(
            "UPDATE frames SET next_wake=? WHERE id=?",
            params![next, frame],
        )?;
        next
    };
    tx.commit()?;
    let _ = prune(db, &c, now);
    Ok((filename, next))
}

pub fn signal(db: &Path, token: &str, pull_id: &str, success: bool) -> Result<Value> {
    super::transact(db, |tx| {
        let displayed: bool = tx.query_row(
            "UPDATE deliveries SET confirmed=CASE WHEN confirmed=1 THEN 1 ELSE ? END WHERE (frame_id,slot) IN
             (SELECT r.frame_id,r.slot FROM receipts r JOIN frames f ON r.frame_id=f.id WHERE f.token=? AND r.pull_id=?)
             RETURNING confirmed=1 AND photo_id IS NOT NULL",
            params![success,token,pull_id], |r| r.get(0),
        ).optional()?.ok_or(UNKNOWN_RECEIPT)?;
        tx.execute("UPDATE frames SET last_seen=?, snapshot=CASE WHEN ? THEN NULL ELSE snapshot END WHERE token=?",
            params![stamp(Timestamp::now()), displayed, token])?;
        Ok(json!({"status":200,"message":"Feedback recorded"}))
    }).map_err(message)
}

pub fn image(db: &Path, filename: &str) -> Result<PathBuf> {
    if !valid_file(filename) {
        return Err("Unknown image".into());
    }
    render_image(db, filename).map_err(message)
}

fn render_image(db: &Path, filename: &str) -> StoreResult<PathBuf> {
    let c = connect(db)?;
    let mut statement = c.prepare(
        "SELECT p.source,d.width,d.height,d.orientation,d.crop,p.id,d.smart_enhance
         FROM deliveries d JOIN photos p ON d.photo_id=p.id
         WHERE d.filename=? AND d.expires_at>? AND p.available AND NOT p.excluded",
    )?;
    let mut rows = statement.query(params![filename, stamp(Timestamp::now())])?;
    let row = rows.next()?.ok_or("Unknown image")?;
    let source: String = row.get(0)?;
    let (width, height, orientation): (u32, u32, String) = (row.get(1)?, row.get(2)?, row.get(3)?);
    let crop = match row.get::<_, Option<String>>(4)? {
        Some(json) => serde_json::from_str(&json)?,
        None => photo_crop(&c, &row.get::<_, String>(5)?, width, height, &orientation)?,
    };
    let smart_enhance = row.get(6)?;
    drop(rows);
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
        crop,
        smart_enhance,
    )?;
    Ok(out)
}

/// The same upright cover rectangle used for the rendered JPEG, without opening the raster.
pub(crate) fn photo_crop(
    c: &Connection,
    photo_id: &str,
    width: u32,
    height: u32,
    orientation: &str,
) -> StoreResult<device::CropRect> {
    let source_size = c.query_row(
        "SELECT width,height FROM photos WHERE id=? AND available AND NOT excluded",
        [photo_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut q = c.prepare_cached(&format!(
        "{} AND r.photo_id=? ORDER BY r.id",
        catalog::CROP_REGIONS
    ))?;
    let subjects = q
        .query_map([photo_id], catalog::crop_subject)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(device::cover_crop(
        source_size,
        (width, height),
        orientation,
        &subjects,
    )?)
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

#[cfg(test)]
mod tests {
    use image::{Rgb, RgbImage};

    use super::*;

    #[test]
    fn cover_protects_a_lone_cats_head_only_when_its_body_does_not_fit() -> StoreResult<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(crate::catalog::SCHEMA)?;
        c.execute_batch(
            "INSERT INTO photos(id,width,height,source,thumb) VALUES('photo',1600,1200,'','');
             INSERT INTO regions(id,photo_id,kind,x,y,w,h,model) VALUES
             ('cat','photo','cat',.05,.05,.80,.90,'pet');",
        )?;
        let portrait = || photo_crop(&c, "photo", 120, 180, "portrait");
        let centered = portrait()?;
        let photo = || catalog::photo(&c, "photo");
        assert_eq!(photo()?["regions"][0].get("head"), Some(&Value::Null));
        let landscape = photo_crop(&c, "photo", 120, 180, "landscape")?;
        assert!(centered.x + centered.w < 0.8);
        c.execute("UPDATE regions SET cat_head='[0.60,0.2,0.20,0.27]'", [])?;
        let shifted = portrait()?;
        assert_eq!(
            photo()?["regions"][0]["head"],
            json!({"x": 0.6, "y": 0.2, "w": 0.2, "h": 0.27})
        );
        assert!((shifted.x + shifted.w - 0.83).abs() < 1e-9, "{shifted:?}");
        assert_eq!(photo_crop(&c, "photo", 120, 180, "landscape")?, landscape);
        c.execute("UPDATE regions SET cat_head='[0.10,0.2,0.20,0.27]'", [])?;
        assert!(portrait()?.x < 0.1);
        c.execute("UPDATE regions SET cat_head='null'", [])?;
        assert_eq!(photo()?["regions"][0].get("head"), Some(&Value::Null));
        assert_eq!(portrait()?, centered);
        c.execute_batch(
            "UPDATE regions SET cat_head='[0.60,0.2,0.20,0.27]';
             INSERT INTO regions(id,photo_id,kind,x,y,w,h,model) VALUES
             ('face','photo','person',.04,.2,.1,.1,'yunet23:v3');",
        )?;
        assert!(portrait()?.x <= 0.04);
        Ok(())
    }

    #[test]
    fn preview_and_render_use_the_stored_face_over_the_larger_body() -> StoreResult<()> {
        let dir = tempfile::tempdir()?;
        let db = dir.path().join("db");
        let sources = dir.path().join("sources");
        let source = sources.join("photo.png");
        let out = dir.path().join("preview_P.jpg");
        std::fs::create_dir(&sources)?;
        RgbImage::from_fn(180, 90, |x, _| {
            Rgb(if x < 90 { [200, 30, 30] } else { [30, 185, 40] })
        })
        .save(&source)?;

        let c = connect(&db)?;
        c.execute_batch(crate::catalog::SCHEMA)?;
        c.execute(
            "INSERT INTO photos(id,width,height,source,thumb) VALUES('photo',180,90,?,'thumb')",
            [source.to_str().ok_or("Invalid test path")?],
        )?;
        c.execute_batch(
            "INSERT INTO regions(id,photo_id,kind,x,y,w,h,model) VALUES
             ('body','photo','person',0.10,0.10,0.30,0.80,'yolox22-person:v2'),
             ('manual','photo','person',0.10,0.10,0.30,0.80,'manual'),
             ('face','photo','person',0.80,0.25,0.10,0.20,'yunet23:v2'),
             ('distant1','photo','person',0.15,0.10,0.04,0.05,'yunet23:v3'),
             ('distant2','photo','person',0.23,0.10,0.04,0.05,'yunet23:v3');
             INSERT INTO labels VALUES('manual','Alex');",
        )?;

        let preview = photo_crop(&c, "photo", 120, 180, "portrait")?;
        assert!(preview.x > 0.5);
        assert_eq!(preview.h, 1.0);
        device::render(&source, &out, 120, 180, "portrait", preview, false)?;
        let rendered = image::open(out)?.into_rgb8();
        assert_eq!(rendered.dimensions(), (120, 180));
        assert!(rendered.pixels().all(|pixel| pixel[1] > 170));
        Ok(())
    }
}
