use std::collections::HashSet;

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    ID_LIMIT, NAME_LIMIT, display_rect, invalidate_library, reject_name, rows, save_label, text,
    thumbnail_badges_sql,
};
use crate::{device::CropRect, engine::StoreResult, selection::THEME_FLOOR};

mod matches;
mod naming;
mod review;
pub use review::{recommendations, unnamed};

// Confirmed labels define a named subject. The planner also uses current
// suggestions, but they never become examples for matching other photos.
pub(crate) const MEMBERS: &str = include_str!("members.sql");
pub const CHANGED: &str = "This group changed. Review it again before saving.";
pub const NOT_FOUND: &str = "Subject not found";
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
               count(*) FILTER (WHERE suggestion IS NULL) AS appearances, count(suggestion),
               count(DISTINCT photo_id) FILTER (WHERE label IS NOT NULL AND recognizable AND NOT excluded),
               max(CASE WHEN suggestion IS NULL THEN recognizable + w*h ELSE -1 END) AS quality,
               {MATCH_PAIR}, captured_at, body_only, cat_head,
               coalesce((SELECT preference FROM subject_preferences p
                         WHERE p.kind=members.kind AND p.name=members.label),'normal') AS preference
        FROM members LEFT JOIN subject_matches ON region_id=id
        GROUP BY subject HAVING count(*) > count(suggestion)
        ORDER BY label IS NULL, appearances DESC, label COLLATE NOCASE, quality DESC, subject");
    rows(c, &sql, [], |row| {
        Ok(json!({
            "cover": appearance(row)?, "key": row.get::<_, String>(8)?,
            "kind": row.get::<_, String>(9)?, "name": row.get::<_, Option<String>>(10)?,
            "photos": row.get::<_, i64>(11)?, "count": row.get::<_, i64>(12)?,
            "suggestions": row.get::<_, i64>(13)?, "examples": row.get::<_, i64>(14)?,
            "match": row.get::<_, Option<i64>>(16)?, "preference": row.get::<_, String>("preference")?
        }))
    })
    .map(Value::Array)
}

pub fn detail(c: &Connection, id: &str) -> Result<Value, String> {
    // Address a group by a region in it, keeping people's names out of request URLs.
    let sql = format!(
        "{MEMBERS}, selected AS MATERIALIZED (
            SELECT * FROM members WHERE subject=(SELECT subject FROM members WHERE id=?1)
        ), requested AS MATERIALIZED (
            SELECT DISTINCT photo_id AS id FROM selected WHERE suggestion IS NULL
        ), {}
        SELECT s.id,s.photo_id,s.x,s.y,s.w,s.h,s.recognizable,s.excluded,s.subject,s.suggestion IS NOT NULL,s.captured_at,
               s.kind='person' AND s.label IS NULL AND s.suggestion IS NULL AND s.recognizable AND NOT s.excluded,
               s.body_only,s.cat_head,b.people,b.cats,b.themes
        FROM selected s LEFT JOIN badges b ON b.id=s.photo_id
        ORDER BY s.captured_at DESC,s.photo_id,s.id",
        thumbnail_badges_sql()
    );
    let mut key = None;
    let mut suggestions = Vec::new();
    let mut members = Vec::new();
    let mut can_match = true;
    let mut stmt = c.prepare(&sql).map_err(super::db_error)?;
    let mut rows = stmt
        .query(params![id, THEME_FLOOR])
        .map_err(super::db_error)?;
    while let Some(row) = rows.next().map_err(super::db_error)? {
        if key.is_none() {
            key = row.get::<_, Option<String>>(8).map_err(super::db_error)?;
        }
        can_match &= row.get::<_, bool>(11).map_err(super::db_error)?;
        let mut member = appearance(row).map_err(super::db_error)?;
        if row.get::<_, bool>(9).map_err(super::db_error)? {
            suggestions.push(member);
        } else {
            for field in ["people", "cats", "themes"] {
                member[field] = json!(row.get::<_, i64>(field).map_err(super::db_error)?);
            }
            members.push(member);
        }
    }
    let key = key.ok_or(NOT_FOUND)?;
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
    let CropRect { x, y, w, h } = display_rect(row)?;
    Ok(json!({
        "id": row.get::<_, String>(0)?, "photo_id": row.get::<_, String>(1)?,
        "x": x, "y": y, "w": w, "h": h,
        "recognizable": row.get::<_, bool>(6)?, "excluded": row.get::<_, bool>(7)?,
        "body_only": row.get::<_, bool>("body_only")?,
        "captured_at": row.get::<_, Option<String>>("captured_at")?
    }))
}

/// Returns whether the edit needs a worker pass. The caller supplies the transaction.
pub fn edit(c: &Connection, input: &Value) -> StoreResult<bool> {
    let op = text(input, "op", 16)?;
    match op {
        "assign" => return naming::edit(c, input).map(|()| true),
        "review" => return review::edit(c, input).map(|()| true),
        "edit" => return edit_named(c, input),
        _ => {}
    }
    let key = text(input, "key", ID_LIMIT)?;
    let group = Group::load(c, key, None)?;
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
            // A split records a separation against everyone left behind, too.
            if selection(input, "member_ids")? != group.members
                || !ids.is_subset(&group.members)
                || ids == group.members
            {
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
                group.validate_name(c, name)?;
                let preference = group.preference(c)?;
                group.name_as(c, name)?;
                if preference != "normal" {
                    group.save_preference(c, name, &preference)?;
                }
                invalidate_matches(c, &group.members)?;
            } else {
                let target_key = text(input, "target", ID_LIMIT)?;
                let target = Group::load(c, target_key, None)?;
                if group.kind != target.kind
                    || ids == target.members
                    || target.members != selection(input, "target_ids")?
                {
                    return Err(CHANGED.into());
                }
                if op == "separate" || input["recommended"] == true {
                    review::validate(c, &[(key, &group.members), (target_key, &target.members)])?;
                }
                match (op, &group.name, &target.name) {
                    ("merge", _, Some(name)) => group.name_as(c, name)?,
                    ("merge", Some(name), None) => target.name_as(c, name)?,
                    _ => decide_unnamed(c, op == "separate", &group.members, &target.members)?,
                }
                invalidate_matches(c, group.members.iter().chain(&target.members))?;
            }
        }
        _ => return Err("Unknown subject operation".into()),
    }
    Ok(true)
}

fn edit_named(c: &Connection, input: &Value) -> StoreResult<bool> {
    let key = text(input, "key", ID_LIMIT)?;
    let previous_name = text(input, "previous_name", NAME_LIMIT)?;
    if input["key"].as_str() != Some(key) || input["previous_name"].as_str() != Some(previous_name)
    {
        return Err(CHANGED.into());
    }
    let name = text(input, "name", NAME_LIMIT)?;
    let preference = preference_input(input, "preference")?;
    let previous = preference_input(input, "previous_preference")?;
    let group = Group::load(c, key, Some(previous_name))?;
    let ids = selection(input, "ids")?;
    if ids != group.members
        || input["ids"].as_array().map(Vec::len) != Some(ids.len())
        || group.preference(c)? != previous
    {
        return Err(CHANGED.into());
    }
    let renamed = previous_name != name;
    if renamed {
        group.validate_name(c, name)?;
        group.name_as(c, name)?;
        invalidate_matches(c, &group.members)?;
    }
    if renamed || preference != previous {
        group.save_preference(c, name, preference)?;
        invalidate_library(c)?;
    }
    Ok(renamed)
}

struct Group {
    name: Option<String>,
    kind: String,
    members: HashSet<String>,
    suggestions: HashSet<String>,
}

impl Group {
    fn load(c: &Connection, key: &str, previous_name: Option<&str>) -> StoreResult<Self> {
        let sql = format!("{MEMBERS} SELECT id,kind,label,suggestion FROM members WHERE subject=?");
        let mut stmt = c.prepare(&sql)?;
        let mut rows = stmt.query([key])?;
        // The cover and other confirmed members can spell the same name differently.
        let mut name_matches = previous_name.is_none();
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
                name_matches |= group.name.as_deref() == previous_name;
            }
        }
        if group.members.is_empty() || !name_matches {
            return Err(CHANGED.into());
        }
        Ok(group)
    }

    fn validate_name(&self, c: &Connection, name: &str) -> StoreResult<()> {
        if !self
            .name
            .as_ref()
            .is_some_and(|n| n.eq_ignore_ascii_case(name))
            && super::exists(c, "SELECT EXISTS(SELECT 1 FROM labels WHERE name=?)", name)?
        {
            return Err("That name is already in use. Merge the subjects instead.".into());
        }
        Ok(())
    }

    fn preference(&self, c: &Connection) -> StoreResult<String> {
        Ok(c.query_row(
            "SELECT preference FROM subject_preferences WHERE kind=? AND name=?",
            params![self.kind, self.name],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .unwrap_or_else(|| "normal".into()))
    }

    fn save_preference(&self, c: &Connection, name: &str, preference: &str) -> StoreResult<()> {
        if preference == "normal" {
            c.execute(
                "DELETE FROM subject_preferences WHERE kind=? AND name=?",
                params![self.kind, name],
            )?;
        } else {
            c.execute(
                "INSERT INTO subject_preferences (kind,name,preference) VALUES (?1,?2,?3)
                 ON CONFLICT (kind,name) DO UPDATE SET name=excluded.name,preference=excluded.preference",
                params![self.kind, name, preference],
            )?;
        }
        Ok(())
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

fn preference_input<'a>(input: &'a Value, key: &str) -> StoreResult<&'a str> {
    match input[key].as_str() {
        Some(value @ ("normal" | "more_often" | "favorite")) => Ok(value),
        _ => Err(format!("{key} must be normal, more_often or favorite").into()),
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
    let mut update =
        c.prepare_cached("UPDATE regions SET cluster_id=?,suggested_name=NULL WHERE id=?")?;
    for id in ids {
        if let Some(name) = old {
            c.execute("DELETE FROM labels WHERE region_id=?", [id])?;
            reject_name(c, id, name)?;
        }
        update.execute(params![cluster, id])?;
    }
    Ok(())
}

fn decide_unnamed(
    c: &Connection,
    separate: bool,
    left: &HashSet<String>,
    right: &HashSet<String>,
) -> StoreResult<()> {
    if separate {
        record_separation(c, left, right)
    } else {
        pin(c, left.iter().chain(right), None, "merge")
    }
}

fn record_separation<'a>(
    c: &Connection,
    left: impl IntoIterator<Item = &'a String>,
    right: impl IntoIterator<Item = &'a String>,
) -> StoreResult<()> {
    let decision = Uuid::new_v4().simple().to_string();
    let mut insert = c.prepare_cached("INSERT INTO subject_separations VALUES (?,?,?)")?;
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
