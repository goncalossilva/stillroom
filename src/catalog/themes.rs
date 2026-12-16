use std::collections::HashSet;

use jiff::{ToSpan, civil::Date};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use super::{PHOTO_THEME_ROWS, db_error, integer, rows, subjects::MEMBERS};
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
    let [confirmed, suggested, possible, rejected] = thumbnails(
        c,
        [
            members(c, id, &name, "confirmed")?,
            members(c, id, &name, "suggested")?,
            members(c, id, &name, "possible")?,
            members(c, id, &name, "rejected")?,
        ],
    )?;
    Ok(json!({
        "id":id, "name":name, "description":description,
        "confirmed":confirmed, "suggested":suggested, "possible":possible, "rejected":rejected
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

fn thumbnails(c: &Connection, sections: [Vec<String>; 4]) -> Result<[Vec<Value>; 4], String> {
    // Keep the membership order, and aggregate only these photos. The engine's
    // read transaction keeps the badges and membership on the same snapshot.
    let sql = format!(
        "{MEMBERS}, requested AS MATERIALIZED (
            SELECT p.id,section.key AS section,photo.key AS position,
                   coalesce(p.date_override,p.captured_at) AS captured_at
            FROM json_each(?1) section, json_each(section.value) photo
            JOIN photos p ON p.id=photo.value
        ), named AS (
            SELECT a.photo_id,count(*) FILTER (WHERE a.kind='person') AS people,
                   count(*) FILTER (WHERE a.kind='cat') AS cats
            FROM requested p CROSS JOIN appearances a ON a.photo_id=p.id
            WHERE a.labelable AND a.label<>'' GROUP BY a.photo_id
        ), effective_themes AS ({PHOTO_THEME_ROWS}), enabled AS (
            SELECT photo_id,count(*) AS themes FROM effective_themes WHERE enabled GROUP BY photo_id
        )
        SELECT p.section,p.id,p.captured_at,coalesce(n.people,0),coalesce(n.cats,0),coalesce(e.themes,0)
        FROM requested p LEFT JOIN named n ON n.photo_id=p.id LEFT JOIN enabled e ON e.photo_id=p.id
        ORDER BY p.section,p.position"
    );
    let mut groups = [const { Vec::new() }; 4];
    for (section, photo) in rows(
        c,
        &sql,
        params![json!(sections).to_string(), THEME_FLOOR],
        |row| {
            Ok((
                row.get::<_, u8>(0)?,
                json!({
                    "id":row.get::<_, String>(1)?, "captured_at":row.get::<_, Option<String>>(2)?,
                    "people":row.get::<_, i64>(3)?, "cats":row.get::<_, i64>(4)?, "themes":row.get::<_, i64>(5)?
                }),
            ))
        },
    )? {
        groups[usize::from(section)].push(photo);
    }
    Ok(groups)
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
                "id":1,"name":"Lights","description":"Lanterns",
                "confirmed":[{"id":"manual","people":0,"cats":0,"themes":1,"captured_at":null}],
                "suggested":[{"id":"score","people":0,"cats":0,"themes":1,"captured_at":null}],
                "possible":[{"id":"weak","people":0,"cats":0,"themes":0,"captured_at":null}],
                "rejected":[{"id":"veto","people":0,"cats":0,"themes":0,"captured_at":null}]
            })
        );
        assert_eq!(detail(&c, 3), Err(NOT_FOUND.into()));
        review(&c, &decision("confirmed", "reset", json!(["manual"])))?;
        assert_eq!(catalog::photo(&c, "manual")?["themes"], json!([]));
        Ok(())
    }

    #[test]
    fn thumbnail_badges_match_photos() -> TestResult {
        let c = db(&json!(["mixed", "confirmed", "possible", "rejected"]))?;
        c.execute_batch(
            "INSERT INTO themes VALUES (3,'Automatic',''),(4,'Weak','');
             INSERT INTO theme_scores VALUES ('mixed',1,.65),('mixed',2,.99),('mixed',3,.8),('mixed',4,.64),
                 ('confirmed',1,.99),('confirmed',2,.8),('possible',1,.62),('rejected',1,.99),('rejected',3,.65);
             INSERT INTO photo_themes VALUES ('mixed','oTHER',0),('mixed','Retired',1),
                 ('confirmed','LIGHTS',1),('confirmed','OTHER',1),('rejected','lights',0);
             UPDATE photos SET captured_at='2024-12-30T23:59:00-03:00' WHERE id='mixed';
             UPDATE photos SET captured_at='2020-06-07T08:09:10+02:00',date_override='2025-01-03' WHERE id='confirmed';
             INSERT INTO regions (id,photo_id,kind,x,y,w,h,model,embedding,suggested_name) VALUES
                 ('face','mixed','person',0,0,.2,.2,'yunet23-sface21:v1',NULL,NULL),
                 ('background-face','mixed','person',.8,.8,.01,.01,'yunet23-sface21:v1',NULL,NULL),
                 ('body','mixed','person',.3,0,.4,.4,'yolox22-person:v1',NULL,NULL),
                 ('background-body','mixed','person',.7,0,.1,.1,'yolox22-person:v1',NULL,NULL),
                 ('drawn','mixed','cat',0,.3,.2,.2,'manual',NULL,NULL),
                 ('unnamed','mixed','person',.4,.4,.2,.2,'manual',NULL,NULL),
                 ('suggestion','mixed','cat',.4,.4,.2,.2,'yolox22-pet-small-9dd4c91:v1',X'00','Biscuit'),
                 ('example1','confirmed','cat',0,0,.2,.2,'yolox22-pet-small-9dd4c91:v1',X'00',NULL),
                 ('example2','possible','cat',0,0,.2,.2,'yolox22-pet-small-9dd4c91:v1',X'00',NULL);
             INSERT INTO labels VALUES ('face','Rosa'),('background-face','Ana'),
                 ('body','Rosa'),('background-body','Luis'),('drawn','Mittens'),('unnamed',''),
                 ('example1','Biscuit'),('example2','Biscuit');",
        )?;

        let detail = detail(&c, 1)?;
        let page = catalog::photos(&c, 0, None, None)?;
        let photos = page["photos"].as_array().ok_or("Missing Photos page")?;
        for (section, id, people, cats, themes, captured_at) in [
            (
                "suggested",
                "mixed",
                2,
                1,
                3,
                Some("2024-12-30T23:59:00-03:00"),
            ),
            ("confirmed", "confirmed", 0, 1, 2, Some("2025-01-03")),
            ("possible", "possible", 0, 1, 0, None),
            ("rejected", "rejected", 0, 0, 1, None),
        ] {
            let photo = photos
                .iter()
                .find(|photo| photo["id"] == id)
                .ok_or("Missing photo")?;
            let regions = photo["regions"].as_array().ok_or("Missing regions")?;
            if id == "mixed" {
                assert!(
                    regions
                        .iter()
                        .any(|region| region["suggested_name"] == "Biscuit")
                );
            }
            // Apply Photos grid's badge rules to the full Photo response.
            let named = |kind| {
                regions
                    .iter()
                    .filter(|region| {
                        region["kind"] == kind
                            && region["labelable"] == true
                            && region["label"]
                                .as_str()
                                .is_some_and(|label| !label.is_empty())
                    })
                    .count()
            };
            let enabled = photo["themes"]
                .as_array()
                .ok_or("Missing themes")?
                .iter()
                .filter(|theme| theme["enabled"] == true)
                .count();
            assert_eq!(
                detail[section],
                json!([{
                    "id":id,"people":named("person"),"cats":named("cat"),"themes":enabled,
                    "captured_at":photo["captured_at"]
                }])
            );
            assert_eq!(
                detail[section],
                json!([{
                    "id":id,"people":people,"cats":cats,"themes":themes,"captured_at":captured_at
                }])
            );
        }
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
        assert_eq!(section_ids(&detail(&c, 1)?, "suggested"), ["a"]);
        review(&c, &confirm)?;
        assert_eq!(review(&c, &confirm), Err(CHANGED.into()));
        review(&c, &decision("confirmed", "reject", json!(["a"])))?;
        c.execute("UPDATE theme_scores SET score=.62 WHERE photo_id='a'", [])?;
        review(&c, &decision("rejected", "reset", json!(["a"])))?;
        let lights = detail(&c, 1)?;
        assert_eq!(section_ids(&lights, "possible"), ["a"]);
        assert_eq!(section_ids(&lights, "rejected"), ["b"]);
        assert_eq!(section_ids(&detail(&c, 2)?, "confirmed"), ["a"]);
        review(&c, &decision("rejected", "reset", json!(["b"])))?;
        assert_eq!(section_ids(&detail(&c, 1)?, "suggested"), ["b"]);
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
            section_ids(&detail(&c, 1)?, "possible"),
            ["a", "camera", "estimate", "manual"]
        );
        c.execute("UPDATE rules SET themes='[\"LIGHTS\"]'", [])?;
        let stale = decision("possible", "confirm", json!(["a", "weak"]));
        assert_eq!(review(&c, &stale), Err(CHANGED.into()));
        let detail = detail(&c, 1)?;
        assert_eq!(
            section_ids(&detail, "possible"),
            ["camera", "manual", "a", "estimate"]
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
        let detail = detail(&c, 1)?;
        assert_eq!(section_ids(&detail, "suggested"), ["800"]);
        assert_eq!(section_ids(&detail, "rejected").len(), 800);
        Ok(())
    }

    fn section_ids<'a>(detail: &'a Value, section: &str) -> Vec<&'a Value> {
        detail[section]
            .as_array()
            .into_iter()
            .flatten()
            .map(|photo| &photo["id"])
            .collect()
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
