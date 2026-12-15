use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, Row, params};
use serde::Deserialize;
use serde_json::Value;

use super::{
    CHANGED, ID_LIMIT, MEMBERS, NAME_LIMIT, invalidate_matches, save_label, selection, text,
};
use crate::engine::StoreResult;

const MAX_SINGLES: usize = 1_000;
const CROP_TOLERANCE: f64 = 1e-6;
type Crop = [f64; 4];

pub(super) fn edit(c: &Connection, input: &Value) -> StoreResult<()> {
    let crops = selected_crops(input)?;
    let (target, target_ids) = match (input.get("target"), input.get("target_ids")) {
        (None, None) => (None, HashSet::new()),
        _ => {
            let target = text(input, "target", ID_LIMIT)?;
            let target_ids = selection(input, "target_ids")?;
            if input["target_ids"].as_array().map(Vec::len) != Some(target_ids.len()) {
                return Err(CHANGED.into());
            }
            (Some(target), target_ids)
        }
    };
    let (kind, label) = validate(c, &crops, target, target_ids)?;
    let name = if target.is_some() {
        label.as_deref().ok_or(CHANGED)?
    } else {
        new_name(c, input, &kind)?
    };
    for id in crops.keys() {
        save_label(c, id, name)?;
    }
    invalidate_matches(c, crops.keys())
}

fn new_name<'a>(c: &Connection, input: &'a Value, kind: &str) -> StoreResult<&'a str> {
    let name = text(input, "name", NAME_LIMIT)?;
    // Like `op: name`, count every confirmed label, not just what's visible in Subjects.
    let same_kind: Option<bool> = c.query_row(
        "SELECT max(r.kind=?2) FROM labels l JOIN regions r ON r.id=l.region_id WHERE l.name=?1",
        [name, kind],
        |row| row.get(0),
    )?;
    match same_kind {
        // Refresh so assigning to this name goes through target membership review.
        Some(true) => Err(CHANGED.into()),
        Some(false) => Err(
            "That name is already in use for a different kind of subject. Choose a different name."
                .into(),
        ),
        None => Ok(name),
    }
}

fn selected_crops(input: &Value) -> StoreResult<HashMap<String, Crop>> {
    let ids = input["ids"]
        .as_array()
        .filter(|ids| !ids.is_empty())
        .ok_or("Select appearances first")?;
    if ids.len() > MAX_SINGLES {
        return Err(format!("Select at most {MAX_SINGLES} appearances at a time").into());
    }
    let boxes = Vec::<Crop>::deserialize(&input["boxes"])
        .ok()
        .filter(|boxes| boxes.len() == ids.len())
        .ok_or("Send one crop for each selected appearance")?;
    let mut crops = HashMap::with_capacity(ids.len());
    for (id, crop) in ids.iter().zip(boxes) {
        let id = id.as_str().ok_or(CHANGED)?;
        if crops.insert(id.to_owned(), crop).is_some() {
            return Err(CHANGED.into());
        }
    }
    Ok(crops)
}

fn validate(
    c: &Connection,
    crops: &HashMap<String, Crop>,
    target: Option<&str>,
    mut target_ids: HashSet<String>,
) -> StoreResult<(String, Option<String>)> {
    // Like the gallery, count all non-suggestions, even excluded and unrecognizable
    // appearances. Singletons can have a cluster key; they needn't be `single:` keys.
    let sql = format!(
        "{MEMBERS}, current AS MATERIALIZED (
            SELECT id,kind,photo_id,label,subject,recognizable+w*h AS quality,x,y,w,h
            FROM members WHERE suggestion IS NULL
        ), singles AS (
            SELECT subject FROM current WHERE subject IN (
                SELECT subject FROM current WHERE id IN (SELECT value FROM json_each(?1))
            ) GROUP BY subject HAVING count(*)=1 AND max(label) IS NULL
        )
        SELECT id,kind,photo_id,label,subject IS ?2 AS is_target,x,y,w,h FROM current
        WHERE subject=?2 OR subject IN (SELECT subject FROM singles)
        ORDER BY is_target DESC,quality DESC,id"
    );
    let ids = crops.keys().collect::<Vec<_>>();
    let mut stmt = c.prepare_cached(&sql)?;
    let mut rows = stmt.query(params![serde_json::to_string(&ids)?, target])?;
    let mut photos = HashSet::new();
    let mut kind = None;
    let mut name = None;
    let mut found = 0;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let row_kind: String = row.get(1)?;
        let photo: String = row.get(2)?;
        if kind.as_ref().is_some_and(|kind| kind != &row_kind) {
            return Err(CHANGED.into());
        }
        kind.get_or_insert(row_kind);
        if row.get::<_, bool>(4)? {
            let label = row.get::<_, Option<String>>(3)?.ok_or(CHANGED)?;
            if !target_ids.remove(&id) {
                return Err(CHANGED.into());
            }
            // Target rows come first; prefer the cover's spelling for new labels.
            name.get_or_insert(label);
            photos.insert(photo);
        } else {
            let crop = crops.get(id.as_str()).ok_or(CHANGED)?;
            if !photos.insert(photo) || !matches_crop(row, crop)? {
                return Err(CHANGED.into());
            }
            found += 1;
        }
    }
    if found != crops.len() || !target_ids.is_empty() {
        return Err(CHANGED.into());
    }
    Ok((kind.ok_or(CHANGED)?, name))
}

fn matches_crop(row: &Row<'_>, crop: &Crop) -> rusqlite::Result<bool> {
    // Face recovery can move a region without changing its id.
    let current: Crop = [row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?];
    Ok(current
        .into_iter()
        .zip(crop)
        .all(|(a, b)| (a - b).abs() <= CROP_TOLERANCE))
}
