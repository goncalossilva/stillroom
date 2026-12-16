use std::collections::HashSet;

use jiff::{ToSpan, civil::Date};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use super::{db_error, integer, rows};
use crate::{calendar::RuleDates, selection::THEME_FLOOR};

pub const CHANGED: &str = "This theme or its photos changed. Review it again before saving.";
pub const NOT_FOUND: &str = "Theme not found";

// Keep excluded photos out of Themes without changing their decisions in Photos.
// A manual decision wins even if the worker has no score for this photo yet.
const MANUAL: &str = "FROM photo_themes m JOIN themes t ON t.name=m.name
    JOIN photos p ON p.id=m.photo_id WHERE p.available AND NOT p.excluded";
const AUTOMATIC: &str = "FROM theme_scores s JOIN themes t ON t.id=s.theme_id
    JOIN photos p ON p.id=s.photo_id WHERE p.available AND NOT p.excluded
    AND NOT EXISTS (SELECT 1 FROM photo_themes m WHERE m.photo_id=s.photo_id AND m.name=t.name)";

pub(super) fn summaries(c: &Connection) -> rusqlite::Result<Vec<Value>> {
    // Only rank eligible matches. Prefer a confirmation, then the best suggestion.
    let mut stmt = c.prepare_cached(&format!(
        "WITH eligible AS (
            SELECT t.id AS theme_id,m.photo_id,NULL AS score {MANUAL} AND m.enabled
            UNION ALL
            SELECT s.theme_id,s.photo_id,s.score {AUTOMATIC} AND s.score>=?1
        ), ranked AS (
            SELECT *,row_number() OVER (
                PARTITION BY theme_id ORDER BY score IS NULL DESC,score DESC,photo_id
            ) AS position FROM eligible
        )
        SELECT t.id,t.name,t.description,max(photo_id) FILTER (WHERE position=1),
               count(photo_id) FILTER (WHERE score IS NULL),count(score)
        FROM themes t LEFT JOIN ranked ON theme_id=t.id
        GROUP BY t.id ORDER BY t.name COLLATE NOCASE,t.id"
    ))?;
    stmt.query_map([THEME_FLOOR], |row| {
        Ok(json!({
            "id":row.get::<_, i64>(0)?, "name":row.get::<_, String>(1)?,
            "description":row.get::<_, String>(2)?, "cover_id":row.get::<_, Option<String>>(3)?,
            "confirmed":row.get::<_, i64>(4)?, "suggested":row.get::<_, i64>(5)?
        }))
    })?
    .collect()
}

pub fn detail(c: &Connection, id: i64) -> Result<Value, String> {
    let (name, description) = theme(c, id)?.ok_or(NOT_FOUND)?;
    let photos = |section| members(c, id, &name, section);
    Ok(json!({
        "id":id, "name":name, "description":description,
        "confirmed":photos("confirmed")?, "suggested":photos("suggested")?,
        "possible":photos("possible")?, "rejected":photos("rejected")?
    }))
}

pub(super) fn review(c: &Connection, input: &Value) -> Result<(), String> {
    let id = integer(input, "id", 1, i64::MAX)?;
    let section = input["section"].as_str().ok_or("Choose a theme section")?;
    let enabled = match (section, input["decision"].as_str()) {
        ("suggested" | "possible" | "rejected", Some("confirm")) => Some(true),
        ("suggested" | "possible" | "confirmed", Some("reject")) => Some(false),
        ("confirmed" | "rejected", Some("reset")) => None,
        _ => return Err("Invalid theme decision".into()),
    };
    let ids = input["ids"]
        .as_array()
        .filter(|ids| (1..=800).contains(&ids.len()))
        .ok_or("Select between 1 and 800 photos")?;
    let (name, description) = theme(c, id)?.ok_or(CHANGED)?;
    if input["name"] != name || input["description"] != description {
        return Err(CHANGED.into());
    }

    // Recheck the section in the engine's write transaction before changing any photo.
    let mut selected = ids
        .iter()
        .map(|value| value.as_str().ok_or(CHANGED))
        .collect::<Result<HashSet<_>, _>>()?;
    if selected.len() != ids.len() {
        return Err(CHANGED.into());
    }
    for photo in members(c, id, &name, section)? {
        selected.remove(photo.as_str());
    }
    if !selected.is_empty() {
        return Err(CHANGED.into());
    }
    let ids = input["ids"].to_string();
    if let Some(enabled) = enabled {
        c.execute(
            "INSERT INTO photo_themes (photo_id,name,enabled)
             SELECT value,?2,?3 FROM json_each(?1) WHERE type='text'
             ON CONFLICT (photo_id,name) DO UPDATE SET enabled=excluded.enabled",
            params![ids, name, enabled],
        )
    } else {
        c.execute(
            "DELETE FROM photo_themes WHERE name=?2 AND photo_id IN (SELECT value FROM json_each(?1))",
            params![ids, name],
        )
    }
    .map(|_| ())
    .map_err(db_error)
}

fn theme(c: &Connection, id: i64) -> Result<Option<(String, String)>, String> {
    c.query_row(
        "SELECT name,description FROM themes WHERE id=?",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
    .map_err(db_error)
}

fn members(c: &Connection, id: i64, name: &str, section: &str) -> Result<Vec<String>, String> {
    match section {
        "confirmed" | "rejected" => rows(
            c,
            &format!(
                "SELECT m.photo_id {MANUAL} AND t.id=?1 AND m.enabled=?2
                 ORDER BY coalesce(p.date_override,p.captured_at) DESC,m.photo_id"
            ),
            params![id, section == "confirmed"],
            |row| row.get(0),
        ),
        "suggested" => rows(
            c,
            &format!(
                "SELECT s.photo_id {AUTOMATIC} AND s.theme_id=?1 AND s.score>=?2
                 ORDER BY s.score DESC,s.photo_id"
            ),
            params![id, THEME_FLOOR],
            |row| row.get(0),
        ),
        "possible" => possible(c, id, &linked_dates(c, name)?).map_err(db_error),
        _ => Err("Unknown theme section".into()),
    }
}

fn linked_dates(c: &Connection, name: &str) -> Result<Vec<RuleDates>, String> {
    rows(
        c,
        "SELECT kind,start,end FROM rules WHERE EXISTS (
            SELECT 1 FROM json_each(rules.themes) WHERE value=?1 COLLATE NOCASE)",
        [name],
        |row| {
            Ok(RuleDates::parse(
                &row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?.as_deref(),
                row.get::<_, Option<String>>(2)?.as_deref(),
            ))
        },
    )?
    .into_iter()
    .collect()
}

// Review the entire band below automatic eligibility. A linked date can reorder
// these photos, never put one in the band or qualify it for a frame.
fn possible(c: &Connection, id: i64, dates: &[RuleDates]) -> rusqlite::Result<Vec<String>> {
    const REVIEW_FLOOR: f64 = 0.60;
    let mut stmt = c.prepare_cached(&format!(
        "SELECT s.photo_id,s.score,substr(coalesce(p.date_override,
            CASE WHEN p.date_source IS NULL OR p.date_source IN ('camera','filename')
            THEN p.captured_at END),1,10)
         {AUTOMATIC} AND s.theme_id=?1 AND s.score>=?2 AND s.score<?3"
    ))?;
    let mut ranked = stmt
        .query_map(params![id, REVIEW_FLOOR, THEME_FLOOR], |row| {
            let mut score: f64 = row.get(1)?;
            if !dates.is_empty()
                && row
                    .get_ref(2)?
                    .as_str()
                    .is_ok_and(|day| near_date(day, dates))
            {
                score += 0.02;
            }
            Ok((score, row.get::<_, String>(0)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    ranked.sort_unstable_by(|(a, left), (b, right)| b.total_cmp(a).then_with(|| left.cmp(right)));
    Ok(ranked.into_iter().map(|(_, photo)| photo).collect())
}

fn near_date(day: &str, dates: &[RuleDates]) -> bool {
    let Ok(day) = day.parse::<Date>() else {
        return false;
    };
    [-1, 0, 1].into_iter().any(|offset| {
        day.checked_add(offset.days())
            .is_ok_and(|near| dates.iter().any(|rule| rule.anchor(near).is_some()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn themes_count_only_visible_matches_and_respect_photo_overrides() -> TestResult {
        let c = db(&json!([
            "manual", "score", "veto", "weak", "pending", "excluded", "gone"
        ]))?;
        c.execute_batch(
            "UPDATE photos SET excluded=1 WHERE id='excluded';
             UPDATE photos SET available=0 WHERE id='gone';
             INSERT INTO theme_scores VALUES ('score',1,.65),('veto',1,.99),('weak',1,.60),
                 ('excluded',1,.99),('gone',1,.98);
             INSERT INTO photo_themes VALUES ('veto','LIGHTS',0),('excluded','Lights',1);",
        )?;
        assert_eq!(summaries(&c)?[0]["cover_id"], "score");
        catalog::mutate(
            &c,
            &json!({"op":"photo_theme", "photo_id":"manual", "name":"lights", "enabled":true}),
        )?;
        assert_eq!(
            summaries(&c)?,
            vec![
                json!({"id":1,"name":"Lights","description":"Lanterns","cover_id":"manual","confirmed":1,"suggested":1}),
                json!({"id":2,"name":"Other","description":"","cover_id":null,"confirmed":0,"suggested":0}),
            ]
        );
        assert_eq!(
            detail(&c, 1)?,
            json!({
                "id":1,"name":"Lights","description":"Lanterns","confirmed":["manual"],
                "suggested":["score"],"possible":["weak"],"rejected":["veto"]
            })
        );
        assert_eq!(detail(&c, 3), Err(NOT_FOUND.into()));
        review(&c, &decision("confirmed", "reset", json!(["manual"])))?;
        assert_eq!(catalog::photo(&c, "manual")?["themes"], json!([]));
        Ok(())
    }

    #[test]
    fn stale_selections_change_nothing_and_reset_uses_the_current_score() -> TestResult {
        let c = db(&json!(["a", "b", "gone", "excluded"]))?;
        c.execute_batch(
            "INSERT INTO theme_scores SELECT id,1,.75 FROM photos;
             INSERT INTO photo_themes VALUES ('a','Other',1),('b','LIGHTS',0);
             UPDATE photos SET excluded=1 WHERE id='excluded';
             UPDATE photos SET available=0 WHERE id='gone';",
        )?;
        let confirm = decision("suggested", "confirm", json!(["a"]));
        for (field, value) in [
            ("id", json!(3)),
            ("name", json!("lights")),
            ("description", json!("Old description")),
            ("section", json!("possible")),
            ("ids", json!(["a", "a"])),
            ("ids", json!(["a", "b"])),
            ("ids", json!(["a", "gone"])),
            ("ids", json!(["a", "excluded"])),
            ("ids", json!(["a", "missing"])),
        ] {
            let mut stale = confirm.clone();
            stale[field] = value;
            assert_eq!(review(&c, &stale), Err(CHANGED.into()), "{stale}");
        }
        assert_eq!(detail(&c, 1)?["suggested"], json!(["a"]));
        review(&c, &confirm)?;
        assert_eq!(review(&c, &confirm), Err(CHANGED.into()));
        review(&c, &decision("confirmed", "reject", json!(["a"])))?;
        c.execute("UPDATE theme_scores SET score=.62 WHERE photo_id='a'", [])?;
        review(&c, &decision("rejected", "reset", json!(["a"])))?;
        assert_eq!(detail(&c, 1)?["possible"], json!(["a"]));
        assert_eq!(detail(&c, 1)?["rejected"], json!(["b"]));
        assert_eq!(detail(&c, 2)?["confirmed"], json!(["a"]));
        review(&c, &decision("rejected", "reset", json!(["b"])))?;
        assert_eq!(detail(&c, 1)?["suggested"], json!(["b"]));
        Ok(())
    }

    #[test]
    fn linked_dates_only_rerank_possible_matches_using_reliable_local_days() -> TestResult {
        let c = db(&json!(["a", "camera", "estimate", "manual", "weak"]))?;
        c.execute_batch(
            "INSERT INTO theme_scores VALUES ('a',1,.64),('camera',1,.639),('estimate',1,.635),('manual',1,.63),('weak',1,.599);
             UPDATE photos SET captured_at='2025-01-02T23:59:00-03:00',date_source='camera' WHERE id IN ('camera','weak');
             UPDATE photos SET captured_at='2024-12-31',date_source='filename_day' WHERE id IN ('estimate','manual');
             UPDATE photos SET date_override='2024-12-31' WHERE id='manual';
             INSERT INTO rules(title,kind,start,end,frame_ids,names,themes,priority)
                VALUES ('Lights','annual','12-31','01-01','[]','[]','[\"Other\"]',1);",
        )?;
        assert_eq!(
            detail(&c, 1)?["possible"],
            json!(["a", "camera", "estimate", "manual"])
        );
        c.execute("UPDATE rules SET themes='[\"LIGHTS\"]'", [])?;
        let stale = decision("possible", "confirm", json!(["a", "weak"]));
        assert_eq!(review(&c, &stale), Err(CHANGED.into()));
        let detail = detail(&c, 1)?;
        assert_eq!(
            detail["possible"],
            json!(["camera", "manual", "a", "estimate"])
        );
        assert_eq!(summaries(&c)?[0]["cover_id"], Value::Null);
        assert_eq!(detail["suggested"], json!([]));
        assert_eq!(catalog::photo(&c, "camera")?["themes"], json!([]));
        review(
            &c,
            &decision("possible", "confirm", json!(["camera", "manual"])),
        )?;
        assert_eq!(summaries(&c)?[0]["confirmed"], 2);
        Ok(())
    }

    #[test]
    fn review_accepts_up_to_eight_hundred_selected_photos() -> TestResult {
        let ids: Vec<_> = (0..801).map(|i| i.to_string()).collect();
        let c = db(&json!(ids))?;
        c.execute("INSERT INTO theme_scores SELECT id,1,.8 FROM photos", [])?;
        for invalid in [json!([]), json!(ids)] {
            assert!(review(&c, &decision("suggested", "reject", invalid)).is_err());
        }
        review(&c, &decision("suggested", "reject", json!(ids[..800])))?;
        assert_eq!(detail(&c, 1)?["suggested"], json!(["800"]));
        Ok(())
    }

    fn db(ids: &Value) -> rusqlite::Result<Connection> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(catalog::SCHEMA)?;
        c.execute_batch(
            "DELETE FROM themes; INSERT INTO themes VALUES (1,'Lights','Lanterns'),(2,'Other','');",
        )?;
        c.execute(
            "INSERT INTO photos(id,width,height,source,thumb) SELECT value,640,480,value,value FROM json_each(?)",
            [ids.to_string()],
        )?;
        Ok(c)
    }

    fn decision(section: &str, decision: &str, ids: Value) -> Value {
        json!({"op":"theme_review", "id":1, "name":"Lights", "description":"Lanterns",
            "section":section, "decision":decision, "ids":ids})
    }
}
