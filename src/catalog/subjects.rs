use std::collections::HashSet;

use rusqlite::{Connection, Row, params};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{ID_LIMIT, NAME_LIMIT, reject_name, rows, save_label, text};
use crate::engine::StoreResult;

mod matches;

// A named subject is still defined by confirmed labels. Unnamed groups and suggestions
// are a review aid only; neither is an input to the frame planner.
pub(super) const MEMBERS: &str = include_str!("members.sql");
pub const CHANGED: &str = "This group changed. Review it again before saving.";
// Check the cached size too: an individual photo edit can shrink a group between passes.
const MATCH_PAIR: &str = "CASE WHEN count(pair) FILTER (
    WHERE label IS NULL AND suggestion IS NULL AND NOT excluded AND pair > 0
) = count(*) AND count(DISTINCT pair) = 1
    AND count(DISTINCT group_size) = 1 AND count(*) = group_size THEN pair END";

pub fn list(c: &Connection) -> Result<Value, String> {
    // SQLite takes the bare columns from the row with the single max(): prefer a
    // recognizable, large portrait and never use a suggestion as the cover.
    let sql = format!("{MEMBERS}
        SELECT id,photo_id,x,y,w,h,recognizable,excluded,subject,kind,label,
               count(DISTINCT photo_id) FILTER (WHERE suggestion IS NULL) AS photos,
               count(*) FILTER (WHERE suggestion IS NULL), count(suggestion),
               count(DISTINCT photo_id) FILTER (WHERE label IS NOT NULL AND recognizable AND NOT excluded),
               max(CASE WHEN suggestion IS NULL THEN recognizable + w*h ELSE -1 END) AS quality,
               {MATCH_PAIR}, captured_at
        FROM members LEFT JOIN subject_matches ON region_id=id
        GROUP BY subject HAVING count(*) > count(suggestion)
        ORDER BY label IS NULL, photos DESC, label COLLATE NOCASE, quality DESC, subject");
    rows(c, &sql, [], |row| {
        Ok(json!({
            "cover": appearance(row)?, "key": row.get::<_, String>(8)?,
            "kind": row.get::<_, String>(9)?, "name": row.get::<_, Option<String>>(10)?,
            "photos": row.get::<_, i64>(11)?, "count": row.get::<_, i64>(12)?,
            "suggestions": row.get::<_, i64>(13)?, "examples": row.get::<_, i64>(14)?,
            "match": row.get::<_, Option<i64>>(16)?
        }))
    })
    .map(Value::Array)
}

pub fn detail(c: &Connection, id: &str) -> Result<Value, String> {
    // Address a group by a region in it, keeping people's names out of request URLs.
    let sql = format!(
        "{MEMBERS}
        SELECT id,photo_id,x,y,w,h,recognizable,excluded,subject,suggestion IS NOT NULL,captured_at,
               kind='person' AND label IS NULL AND suggestion IS NULL AND recognizable AND NOT excluded
        FROM members WHERE subject=(SELECT subject FROM members WHERE id=?1)
        ORDER BY captured_at DESC,photo_id,id"
    );
    let mut key = None;
    let mut suggestions = Vec::new();
    let mut members = Vec::new();
    let mut can_match = true;
    let mut stmt = c.prepare(&sql).map_err(super::db_error)?;
    let mut rows = stmt.query([id]).map_err(super::db_error)?;
    while let Some(row) = rows.next().map_err(super::db_error)? {
        if key.is_none() {
            key = row.get::<_, Option<String>>(8).map_err(super::db_error)?;
        }
        can_match &= row.get::<_, bool>(11).map_err(super::db_error)?;
        let collection = if row.get::<_, bool>(9).map_err(super::db_error)? {
            &mut suggestions
        } else {
            &mut members
        };
        collection.push(appearance(row).map_err(super::db_error)?);
    }
    let key = key.ok_or("Subject not found")?;
    let likely_matches = if can_match {
        matches::likely(c, &key)?
    } else {
        Vec::new()
    };
    Ok(json!({
        "key":key, "members":members, "suggestions":suggestions, "likely_matches":likely_matches
    }))
}

fn appearance(row: &Row<'_>) -> rusqlite::Result<Value> {
    Ok(json!({
        "id": row.get::<_, String>(0)?, "photo_id": row.get::<_, String>(1)?,
        "x": row.get::<_, f64>(2)?, "y": row.get::<_, f64>(3)?,
        "w": row.get::<_, f64>(4)?, "h": row.get::<_, f64>(5)?,
        "recognizable": row.get::<_, bool>(6)?, "excluded": row.get::<_, bool>(7)?,
        "captured_at": row.get::<_, Option<String>>("captured_at")?
    }))
}

pub fn edit(c: &Connection, input: &Value) -> StoreResult<()> {
    let key = text(input, "key", ID_LIMIT)?;
    let group = Group::load(c, key)?;
    let op = text(input, "op", 16)?;
    let ids = selection(input, "ids")?;
    match op {
        "confirm" | "reject" => {
            let name = group.name.as_deref().ok_or(CHANGED)?;
            if !ids.is_subset(&group.suggestions) {
                return Err(CHANGED.into());
            }
            for id in &ids {
                if op == "confirm" {
                    save_label(c, id, name)?;
                } else {
                    reject_name(c, id, name)?;
                }
            }
            invalidate_matches(c, &ids)?;
        }
        "split" => {
            if !ids.is_subset(&group.members) || ids == group.members {
                return Err(CHANGED.into());
            }
            record_separation(c, &ids, group.members.difference(&ids))?;
            pin(c, &ids, group.name.as_deref(), op)?;
            invalidate_matches(c, &group.members)?;
        }
        "name" | "merge" | "separate" => {
            // Never decide a new appearance that arrived after the review screen loaded.
            if ids != group.members {
                return Err(CHANGED.into());
            }
            if op == "name" {
                let name = text(input, "name", NAME_LIMIT)?;
                if !group
                    .name
                    .as_ref()
                    .is_some_and(|n| n.eq_ignore_ascii_case(name))
                    && super::exists(c, "SELECT EXISTS(SELECT 1 FROM labels WHERE name=?)", name)?
                {
                    return Err("That name is already in use. Merge the subjects instead.".into());
                }
                group.name_as(c, name)?;
                invalidate_matches(c, &group.members)?;
            } else {
                let target_key = text(input, "target", ID_LIMIT)?;
                let target = Group::load(c, target_key)?;
                if group.kind != target.kind
                    || ids == target.members
                    || target.members != selection(input, "target_ids")?
                {
                    return Err(CHANGED.into());
                }
                if (op == "separate" || input["recommended"] == true)
                    && !compatible_pair(c, key, target_key)?
                {
                    return Err(CHANGED.into());
                }
                let members = group.members.iter().chain(&target.members);
                if op == "separate" {
                    record_separation(c, &group.members, &target.members)?;
                } else {
                    match (&group.name, &target.name) {
                        (_, Some(name)) => group.name_as(c, name)?,
                        (Some(name), None) => target.name_as(c, name)?,
                        (None, None) => pin(c, members.clone(), None, op)?,
                    }
                }
                invalidate_matches(c, members)?;
            }
        }
        _ => return Err("Unknown subject operation".into()),
    }
    Ok(())
}

struct Group {
    name: Option<String>,
    kind: String,
    members: HashSet<String>,
    suggestions: HashSet<String>,
}

impl Group {
    fn load(c: &Connection, key: &str) -> StoreResult<Self> {
        let sql = format!("{MEMBERS} SELECT id,kind,label,suggestion FROM members WHERE subject=?");
        let mut stmt = c.prepare(&sql)?;
        let mut rows = stmt.query([key])?;
        let mut group = Self {
            name: None,
            kind: String::new(),
            members: HashSet::new(),
            suggestions: HashSet::new(),
        };
        while let Some(row) = rows.next()? {
            if row.get::<_, Option<String>>(3)?.is_some() {
                group.suggestions.insert(row.get(0)?);
            } else {
                group.kind = row.get(1)?;
                group.name = row.get(2)?;
                group.members.insert(row.get(0)?);
            }
        }
        if group.members.is_empty() {
            return Err(CHANGED.into());
        }
        Ok(group)
    }

    fn name_as(&self, c: &Connection, name: &str) -> StoreResult<()> {
        let Some(old) = &self.name else {
            for id in &self.members {
                save_label(c, id, name)?;
            }
            return Ok(());
        };
        c.execute(
            "UPDATE labels SET name=?2 WHERE name=?1 AND region_id IN
                   (SELECT id FROM regions WHERE kind=?3)",
            params![old, name, self.kind],
        )?;
        c.execute(
            "UPDATE OR IGNORE rejections SET name=?2 WHERE name=?1 AND region_id IN
                   (SELECT id FROM regions WHERE kind=?3)",
            params![old, name, self.kind],
        )?;
        if !old.eq_ignore_ascii_case(name) {
            c.execute(
                "DELETE FROM rejections WHERE name=?1 AND region_id IN
                       (SELECT id FROM regions WHERE kind=?2)",
                params![old, self.kind],
            )?;
        }
        c.execute("UPDATE regions SET suggested_name=?2 WHERE suggested_name=?1 COLLATE NOCASE AND kind=?3",
                  params![old,name,self.kind])?;
        // Calendar names are shared across kinds. Preserve both if a person and cat
        // previously shared the same name, and deduplicate when merging two names.
        c.execute("UPDATE rules SET names=(SELECT json_group_array(name) FROM (
                   SELECT DISTINCT CASE WHEN value=?1 COLLATE NOCASE THEN ?2 ELSE value END COLLATE NOCASE AS name
                   FROM json_each(rules.names)
                   UNION SELECT ?1 WHERE ?1<>?2 COLLATE NOCASE AND EXISTS(SELECT 1 FROM labels WHERE name=?1)))
                   WHERE EXISTS(SELECT 1 FROM json_each(rules.names) WHERE value=?1 COLLATE NOCASE)", [old,name])?;
        Ok(())
    }
}

fn selection(input: &Value, key: &str) -> StoreResult<HashSet<String>> {
    let ids = input[key]
        .as_array()
        .filter(|v| !v.is_empty())
        .ok_or("Select appearances first")?;
    ids.iter()
        .map(|id| Ok(id.as_str().ok_or(CHANGED)?.to_owned()))
        .collect()
}

fn pin<'a>(
    c: &Connection,
    ids: impl IntoIterator<Item = &'a String>,
    old: Option<&str>,
    op: &str,
) -> StoreResult<()> {
    let cluster = format!("manual:{op}:{}", Uuid::new_v4().simple());
    let mut update = c.prepare("UPDATE regions SET cluster_id=?,suggested_name=NULL WHERE id=?")?;
    for id in ids {
        if let Some(name) = old {
            c.execute("DELETE FROM labels WHERE region_id=?", [id])?;
            reject_name(c, id, name)?;
        }
        update.execute(params![cluster, id])?;
    }
    Ok(())
}

// The worker can recommend a different partner while the dialog is open. The
// exact members were checked above; only a real conflict invalidates the review.
fn compatible_pair(c: &Connection, key: &str, target: &str) -> rusqlite::Result<bool> {
    c.query_row(
        &format!(
            "{MEMBERS}, reviewed AS (
            SELECT *, count(*) OVER (PARTITION BY subject) AS size
            FROM members LEFT JOIN subject_matches ON region_id=id WHERE subject IN (?1,?2)
        ) SELECT NOT EXISTS (
            SELECT 1 FROM reviewed WHERE label IS NOT NULL OR suggestion IS NOT NULL
                OR excluded OR NOT recognizable OR size<>group_size
        ) AND NOT EXISTS (
            SELECT 1 FROM reviewed GROUP BY photo_id HAVING count(DISTINCT subject)>1
        ) AND NOT EXISTS (
            SELECT 1 FROM reviewed a JOIN subject_separations l ON l.region_id=a.id
            JOIN subject_separations r ON l.decision=r.decision AND l.side<>r.side
            JOIN reviewed b ON b.id=r.region_id WHERE a.subject<>b.subject
        )"
        ),
        [key, target],
        |row| row.get(0),
    )
}

fn record_separation<'a>(
    c: &Connection,
    left: impl IntoIterator<Item = &'a String>,
    right: impl IntoIterator<Item = &'a String>,
) -> StoreResult<()> {
    let decision = Uuid::new_v4().simple().to_string();
    let mut insert = c.prepare("INSERT INTO subject_separations VALUES (?,?,?)")?;
    let sides = left
        .into_iter()
        .map(|id| (id, 0))
        .chain(right.into_iter().map(|id| (id, 1)));
    for (id, side) in sides {
        insert.execute(params![id, decision, side])?;
    }
    Ok(())
}

fn invalidate_matches<'a>(
    c: &Connection,
    ids: impl IntoIterator<Item = &'a String>,
) -> StoreResult<()> {
    // Remove the other half of an affected pair as well as the edited appearances.
    let ids = serde_json::to_string(&ids.into_iter().collect::<Vec<_>>())?;
    c.execute(
        "DELETE FROM subject_matches WHERE pair IN
         (SELECT pair FROM subject_matches WHERE region_id IN (SELECT value FROM json_each(?)))",
        [ids],
    )?;
    Ok(())
}
