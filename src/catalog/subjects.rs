use std::collections::HashSet;

use rusqlite::{Connection, Row, params};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{ID_LIMIT, NAME_LIMIT, reject_name, rows, save_label, text};
use crate::engine::StoreResult;

// A named subject is still defined by confirmed labels. Unnamed groups and suggestions
// are a review aid only; neither is an input to the frame planner.
pub(super) const MEMBERS: &str = include_str!("members.sql");
const CHANGED: &str = "These appearances changed. Refresh Subjects and try again.";

pub fn list(c: &Connection) -> Result<Value, String> {
    // SQLite takes the bare columns from the row with the single max(): prefer a
    // recognizable, large portrait and never use a suggestion as the cover.
    let sql = format!("{MEMBERS}
        SELECT id,photo_id,x,y,w,h,recognizable,excluded,subject,kind,label,
               count(DISTINCT photo_id) FILTER (WHERE suggestion IS NULL) AS photos,
               count(*) FILTER (WHERE suggestion IS NULL), count(suggestion),
               count(DISTINCT photo_id) FILTER (WHERE label IS NOT NULL AND recognizable AND NOT excluded),
               max(CASE WHEN suggestion IS NULL THEN recognizable + w*h ELSE -1 END) AS quality
        FROM members GROUP BY subject HAVING count(*) > count(suggestion)
        ORDER BY label IS NULL, photos DESC, label COLLATE NOCASE, quality DESC, subject");
    rows(c, &sql, [], |row| {
        Ok(json!({
            "cover": appearance(row)?, "key": row.get::<_, String>(8)?,
            "kind": row.get::<_, String>(9)?, "name": row.get::<_, Option<String>>(10)?,
            "photos": row.get::<_, i64>(11)?, "count": row.get::<_, i64>(12)?,
            "suggestions": row.get::<_, i64>(13)?, "examples": row.get::<_, i64>(14)?
        }))
    })
    .map(Value::Array)
}

pub fn detail(c: &Connection, id: &str) -> Result<Value, String> {
    // Address a group by a region in it, keeping people's names out of request URLs.
    let sql = format!(
        "{MEMBERS}
        SELECT id,photo_id,x,y,w,h,recognizable,excluded,subject,suggestion IS NOT NULL
        FROM members WHERE subject=(SELECT subject FROM members WHERE id=?1)
        ORDER BY captured_at DESC,photo_id,id"
    );
    let mut key = None;
    let mut suggestions = Vec::new();
    let mut members = Vec::new();
    let mut stmt = c.prepare(&sql).map_err(super::db_error)?;
    let mut rows = stmt.query([id]).map_err(super::db_error)?;
    while let Some(row) = rows.next().map_err(super::db_error)? {
        if key.is_none() {
            key = row.get::<_, Option<String>>(8).map_err(super::db_error)?;
        }
        let collection = if row.get::<_, bool>(9).map_err(super::db_error)? {
            &mut suggestions
        } else {
            &mut members
        };
        collection.push(appearance(row).map_err(super::db_error)?);
    }
    let key = key.ok_or("Subject not found")?;
    Ok(json!({"key":key, "members":members, "suggestions":suggestions}))
}

fn appearance(row: &Row<'_>) -> rusqlite::Result<Value> {
    Ok(json!({
        "id": row.get::<_, String>(0)?, "photo_id": row.get::<_, String>(1)?,
        "x": row.get::<_, f64>(2)?, "y": row.get::<_, f64>(3)?,
        "w": row.get::<_, f64>(4)?, "h": row.get::<_, f64>(5)?,
        "recognizable": row.get::<_, bool>(6)?, "excluded": row.get::<_, bool>(7)?
    }))
}

pub fn edit(c: &Connection, input: &Value) -> StoreResult<()> {
    let group = Group::load(c, text(input, "key", ID_LIMIT)?)?;
    let op = text(input, "op", 16)?;
    let ids = selection(input, "ids")?;
    match op {
        "confirm" | "reject" => {
            let name = group.name.as_deref().ok_or(CHANGED)?;
            if !ids.is_subset(&group.suggestions) {
                return Err(CHANGED.into());
            }
            for id in ids {
                if op == "confirm" {
                    save_label(c, &id, name)?;
                } else {
                    reject_name(c, &id, name)?;
                }
            }
        }
        "split" => {
            if !ids.is_subset(&group.members) || ids == group.members {
                return Err(CHANGED.into());
            }
            pin(c, ids, group.name.as_deref())?;
        }
        "name" | "merge" => {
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
            } else {
                let target = Group::load(c, text(input, "target", ID_LIMIT)?)?;
                if group.kind != target.kind
                    || ids == target.members
                    || target.members != selection(input, "target_ids")?
                {
                    return Err(CHANGED.into());
                }
                match (&group.name, &target.name) {
                    (_, Some(name)) => group.name_as(c, name)?,
                    (Some(name), None) => target.name_as(c, name)?,
                    (None, None) => pin(c, group.members.into_iter().chain(target.members), None)?,
                }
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

fn pin(
    c: &Connection,
    ids: impl IntoIterator<Item = String>,
    old: Option<&str>,
) -> StoreResult<()> {
    let cluster = format!("manual:{}", Uuid::new_v4().simple());
    let mut update = c.prepare("UPDATE regions SET cluster_id=?,suggested_name=NULL WHERE id=?")?;
    for id in ids {
        if let Some(name) = old {
            c.execute("DELETE FROM labels WHERE region_id=?", [&id])?;
            reject_name(c, &id, name)?;
        }
        update.execute(params![cluster, id])?;
    }
    Ok(())
}
