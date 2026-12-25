use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, Row, params};
use serde_json::Value;

use super::{
    CHANGED, ID_LIMIT, MEMBERS, NAME_LIMIT, invalidate_matches, save_label, selection, text,
};
use crate::{catalog::display_rect, device::CropRect, engine::StoreResult};

const MAX_APPEARANCES: usize = 1_000;
const CROP_TOLERANCE: f64 = 1e-6;
type Crop = [f64; 4];

#[derive(Default)]
struct Sources<'a> {
    keys: HashSet<&'a str>,
    members: HashMap<String, (&'a str, Crop)>,
}

pub(super) fn edit(c: &Connection, input: &Value) -> StoreResult<()> {
    let sources = Sources::parse(input)?;
    let (target, target_ids) = match (input.get("target"), input.get("target_ids")) {
        (None, None) => (None, HashSet::new()),
        _ => {
            let target = exact_key(input, "target")?;
            let target_ids = selection(input, "target_ids")?;
            if input["target_ids"].as_array().map(Vec::len) != Some(target_ids.len())
                || sources.keys.contains(target)
                || target_ids.iter().any(|id| sources.members.contains_key(id))
            {
                return Err(CHANGED.into());
            }
            (Some(target), target_ids)
        }
    };
    let (kind, label) = validate(c, &sources, target, target_ids)?;
    let name = if target.is_some() {
        label.as_deref().ok_or(CHANGED)?
    } else {
        new_name(c, input, &kind)?
    };
    for id in sources.members.keys() {
        save_label(c, id, name)?;
    }
    invalidate_matches(c, sources.members.keys())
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

impl<'a> Sources<'a> {
    fn parse(input: &'a Value) -> StoreResult<Self> {
        let groups = input["groups"]
            .as_array()
            .filter(|groups| !groups.is_empty())
            .ok_or("Select appearances first")?;
        let mut sources = Self::default();
        for group in groups {
            let key = exact_key(group, "key")?;
            let members = group["members"]
                .as_array()
                .filter(|members| !members.is_empty())
                .ok_or("Select appearances first")?;
            if members.len() > MAX_APPEARANCES - sources.members.len() {
                return Err(
                    format!("Select at most {MAX_APPEARANCES} appearances at a time").into(),
                );
            }
            if !sources.keys.insert(key) {
                return Err(CHANGED.into());
            }
            for member in members {
                let id = member["id"].as_str().ok_or(CHANGED)?;
                let [Some(x), Some(y), Some(w), Some(h)] =
                    ["x", "y", "w", "h"].map(|field| member[field].as_f64())
                else {
                    return Err("Send one crop for each selected appearance".into());
                };
                if sources
                    .members
                    .insert(id.to_owned(), (key, [x, y, w, h]))
                    .is_some()
                {
                    return Err(CHANGED.into());
                }
            }
        }
        Ok(sources)
    }
}

fn exact_key<'a>(input: &'a Value, field: &str) -> StoreResult<&'a str> {
    let key = text(input, field, ID_LIMIT)?;
    if input[field].as_str() != Some(key) {
        return Err(CHANGED.into());
    }
    Ok(key)
}

fn validate(
    c: &Connection,
    sources: &Sources<'_>,
    target: Option<&str>,
    mut target_ids: HashSet<String>,
) -> StoreResult<(String, Option<String>)> {
    // Read every current member of the requested keys together, not just the submitted IDs.
    // Like the gallery, include excluded and unrecognizable appearances but not suggestions.
    let sql = format!(
        "{MEMBERS}
        SELECT id,kind,photo_id,label,subject,x,y,w,h,cat_head FROM members
        WHERE suggestion IS NULL
          AND subject IN (SELECT value FROM json_each(?1) UNION ALL SELECT ?2)
        ORDER BY (subject IS ?2) DESC,recognizable+w*h DESC,id"
    );
    let mut stmt = c.prepare_cached(&sql)?;
    let mut rows = stmt.query(params![serde_json::to_string(&sources.keys)?, target])?;
    let mut photos = HashSet::new();
    let mut kind = None;
    let mut target_name = None;
    let mut found = 0;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let row_kind: String = row.get(1)?;
        let photo: String = row.get(2)?;
        let label: Option<String> = row.get(3)?;
        let subject: String = row.get(4)?;
        if kind.as_ref().is_some_and(|kind| kind != &row_kind) {
            return Err(CHANGED.into());
        }
        kind.get_or_insert(row_kind);
        if target == Some(subject.as_str()) {
            if !target_ids.remove(&id) {
                return Err(CHANGED.into());
            }
            // Target rows come first; prefer the cover's spelling for new labels.
            target_name.get_or_insert(label.ok_or(CHANGED)?);
            photos.insert(photo);
        } else {
            let (key, crop) = sources.members.get(id.as_str()).ok_or(CHANGED)?;
            if *key != subject
                || label.is_some()
                || !photos.insert(photo)
                || !matches_crop(row, crop)?
            {
                return Err(CHANGED.into());
            }
            found += 1;
        }
    }
    // Distinct IDs and a matching key for each row also rule out missing members or keys.
    if found != sources.members.len() || !target_ids.is_empty() {
        return Err(CHANGED.into());
    }
    Ok((kind.ok_or(CHANGED)?, target_name))
}

fn matches_crop(row: &Row<'_>, crop: &Crop) -> rusqlite::Result<bool> {
    // The worker can update the reviewed crop without changing the region ID.
    let CropRect { x, y, w, h } = display_rect(row)?;
    Ok([x, y, w, h]
        .into_iter()
        .zip(crop)
        .all(|(a, b)| (a - b).abs() <= CROP_TOLERANCE))
}
