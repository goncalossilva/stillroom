//! One-time upgrade of ordinary picks still visible in Current and Preview.
use std::collections::BTreeMap;

use jiff::Timestamp;
use rusqlite::{Connection, Row, params};

use super::{
    Panel, Photo, Planned, Planner, References, Result, choose, cover_crop, load_history,
    load_photos,
};
use crate::timestamps::parse;

pub(crate) fn refresh_explanations(db: &Connection) -> Result<()> {
    // Include holds: they consume a turn without picking a photo.
    db.execute_batch(
        "CREATE TEMP VIEW turns AS
         SELECT rowid AS delivery,frame_id,slot,photo_id,reason,width,height,orientation,crop,offered_at,NULL AS local_day
         FROM main.deliveries
         UNION ALL
         SELECT NULL,p.frame_id,p.slot,p.photo_id,p.reason,f.width,f.height,f.orientation,NULL,NULL,p.local_day
         FROM plans p JOIN frames f ON p.frame_id=f.id AND p.slot=f.next_wake",
    )?;
    let mut targets = db.prepare(
        "SELECT t.*,coalesce((SELECT max(d.rowid) FROM main.deliveries d
                              WHERE d.frame_id=t.frame_id AND (t.delivery IS NULL OR d.rowid<t.delivery)),0) AS previous
         FROM turns t WHERE t.photo_id IS NOT NULL
           AND t.reason GLOB 'Household rotation: Picked from * available photos.*'
           AND (t.delivery IS NULL OR t.delivery=(SELECT rowid FROM main.deliveries
                WHERE frame_id=t.frame_id AND confirmed=1 AND photo_id IS NOT NULL
                ORDER BY offered_at DESC,rowid DESC LIMIT 1))",
    )?;
    let targets = targets
        .query_map([], |row| {
            Ok(Turn {
                delivery: row.get("delivery")?,
                frame: row.get("frame_id")?,
                slot: row.get("slot")?,
                photo: row.get("photo_id")?,
                reason: row.get("reason")?,
                panel: panel(row)?,
                crop: row.get("crop")?,
                offered: row.get("offered_at")?,
                day: row.get("local_day")?,
                previous: row.get("previous")?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut updated = 0;
    let mut planner = Planner::new(db)?;
    let now = Timestamp::now();
    for turn in targets {
        let Some(reason) = turn.replay(&mut planner, now)? else {
            continue;
        };
        let reason = format!("Reconstructed: {reason}");
        updated += if let Some(id) = turn.delivery {
            db.execute(
                "UPDATE main.deliveries SET reason=? WHERE rowid=?",
                params![reason, id],
            )?
        } else {
            db.execute(
                "UPDATE plans SET reason=? WHERE frame_id=?",
                params![reason, turn.frame],
            )?
        };
    }
    if updated > 0 {
        db.execute("UPDATE config SET frame_revision=frame_revision+1", [])?;
    }
    db.execute_batch("DROP VIEW temp.turns")?;
    Ok(())
}

struct Turn {
    delivery: Option<i64>,
    frame: String,
    slot: String,
    photo: String,
    reason: String,
    panel: Panel,
    crop: Option<String>,
    offered: Option<String>,
    day: Option<String>,
    previous: i64,
}

impl Turn {
    fn replay(&self, planner: &mut Planner<'_>, now: Timestamp) -> Result<Option<String>> {
        let (Ok(slot), Ok(offered)) = (
            parse(&self.slot),
            self.offered.as_deref().map(parse).transpose(),
        ) else {
            return Ok(None);
        };
        let day = planner.local_date(slot.max(offered.unwrap_or(now)));
        if self
            .day
            .as_ref()
            .is_some_and(|date| *date != day.to_string())
            || planner.rule_id(&self.frame, day)?.is_some()
        {
            return Ok(None);
        }
        // A pull consumes one frame's plan. Its replacement is normally picked
        // before the next pull. Shadow deliveries on this migration connection
        // so both planner history windows end at the same preceding offer.
        let db = planner.db;
        db.execute(
            "CREATE TEMP TABLE deliveries AS SELECT rowid,frame_id,slot,photo_id,offered_at,confirmed
             FROM main.deliveries WHERE rowid<=?",
            [self.previous],
        )?;
        let reason = self.compare(db)?;
        db.execute_batch("DROP TABLE temp.deliveries")?;
        Ok(reason)
    }

    fn compare(&self, db: &Connection) -> Result<Option<String>> {
        let photos = load_photos(db)?;
        let count = photos.values().filter(|p| p.eligible).count();
        if !self.reason.starts_with(&format!(
            "Household rotation: Picked from {count} available photos."
        )) {
            return Ok(None);
        }
        let Some(photo) = photos.get(&self.photo).filter(|p| p.eligible) else {
            return Ok(None);
        };
        if self.delivery.is_some() {
            let Ok(crop) = cover_crop(
                photo.size,
                self.panel.size,
                &self.panel.orientation,
                photo.regions.iter().map(|r| &r.subject),
            ) else {
                return Ok(None);
            };
            if self.crop.as_deref() != Some(&serde_json::json!(crop).to_string()) {
                return Ok(None);
            }
        }
        let planned = self.other_picks(db, &photos)?;
        let replay = || -> Result<_> {
            let history = load_history(db)?;
            let refs = References {
                // Reconstruct picks made before smaller repeat bonuses were softened.
                legacy_preferences: true,
                ..References::new(&self.frame, &history, &planned, &photos)
            };
            let pick = choose(&photos, &refs, None, &self.panel);
            Ok((pick.photo_id.as_ref() == Some(&self.photo)).then_some(pick.reason))
        };
        let settled = replay()?;
        // A shared wake may have been planned before acknowledgements arrived.
        // They have no timestamps. Don't claim a reason if both versions pick
        // the saved photo but disagree about its advantage.
        let pending = db.execute(
            "UPDATE temp.deliveries SET confirmed=NULL WHERE confirmed=1
             AND slot=(SELECT slot FROM temp.deliveries WHERE rowid=?1)
             AND EXISTS (SELECT 1 FROM main.deliveries d WHERE d.slot=deliveries.slot AND d.frame_id<>?2)",
            params![self.previous, self.frame],
        )?;
        if pending == 0 {
            return Ok(settled);
        }
        let early = replay()?;
        if settled.is_some() && early.is_some() && settled != early {
            return Ok(None);
        }
        Ok(settled.or(early))
    }

    // Another frame's next offer (or still-cached plan) is the best record
    // of what was reserved when this turn was planned.
    fn other_picks<'a>(
        &self,
        db: &Connection,
        photos: &'a BTreeMap<String, Photo>,
    ) -> Result<Planned<'a>> {
        let mut planned = Planned::default();
        let mut others = db.prepare(
            "SELECT * FROM (
                SELECT *,row_number() OVER (PARTITION BY frame_id ORDER BY delivery NULLS LAST) AS n
                FROM turns WHERE frame_id<>? AND (delivery>? OR delivery IS NULL)
             ) WHERE n=1 AND photo_id IS NOT NULL",
        )?;
        let mut rows = others.query(params![self.frame, self.previous])?;
        while let Some(row) = rows.next()? {
            let weight = if self.previous == 0 {
                // On an initial batch only earlier picks are visible.
                let other = (
                    row.get_ref("slot")?.as_str()?,
                    row.get_ref("frame_id")?.as_str()?,
                );
                if other >= (self.slot.as_str(), self.frame.as_str()) {
                    continue;
                }
                1.0
            } else {
                0.9
            };
            planned.add(row.get("photo_id")?, weight, &panel(row)?, photos);
        }
        Ok(planned)
    }
}

fn panel(row: &Row<'_>) -> rusqlite::Result<Panel> {
    Ok(Panel {
        size: (row.get("width")?, row.get("height")?),
        orientation: row.get("orientation")?,
    })
}
