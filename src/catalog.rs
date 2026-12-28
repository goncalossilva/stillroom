use rusqlite::{Connection, OptionalExtension, Params, Row, params, types::Type};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::calendar::{Cadence, RuleDates, parse_times, parse_timezone};
use crate::device::{CropRect, CropSubject};

pub mod subjects;
pub mod themes;

pub(crate) const SUBJECT_PREFERENCES_SCHEMA: &str = include_str!("catalog/subject_preferences.sql");
pub(crate) const SCHEMA: &str = concat!(
    include_str!("schema.sql"),
    include_str!("classified_regions.sql"),
    include_str!("catalog/subject_preferences.sql")
);

// Score and render the same crop. Keep unlabeled bodies for geometry, and use
// the same current suggestions as Subjects without treating them as labels.
pub(crate) const CROP_REGIONS: &str = concat!(
    include_str!("catalog/members.sql"),
    "SELECT r.photo_id,coalesce(r.label,r.suggestion) AS name,r.label IS NOT NULL AS tagged,
            r.x,r.y,r.w,r.h,r.kind='cat' AS cat,r.face,r.cat_head,r.id,r.kind
     FROM detections r WHERE NOT r.background"
);

pub(crate) fn crop_subject(row: &Row<'_>) -> rusqlite::Result<CropSubject> {
    Ok(CropSubject {
        rect: read_rect(row)?,
        face: row.get("face")?,
        named: row.get_ref("name")? != rusqlite::types::ValueRef::Null,
        cat_head: read_head(row)?,
    })
}

// Show and validate the same crop everywhere a user reviews an appearance.
// Frame selection and rendering need the full detection and head separately.
pub(crate) fn display_rect(row: &Row<'_>) -> rusqlite::Result<CropRect> {
    match read_head(row)? {
        Some(head) if head.is_valid() => Ok(head),
        _ => read_rect(row),
    }
}

fn read_rect(row: &Row<'_>) -> rusqlite::Result<CropRect> {
    Ok(CropRect {
        x: row.get("x")?,
        y: row.get("y")?,
        w: row.get("w")?,
        h: row.get("h")?,
    })
}

fn read_head(row: &Row<'_>) -> rusqlite::Result<Option<CropRect>> {
    let head: Option<String> = row.get("cat_head")?;
    Ok(head.and_then(|json| serde_json::from_str(&json).ok()))
}

pub const PHOTO_NOT_FOUND: &str = "Photo not found";
pub const DATE_CHANGED: &str = "This photo’s date changed. Reopen the photo to review it.";
pub const RULE_CHANGED: &str = "This special date changed. Reopen it to review the latest version.";
const PAGE_SIZE: i64 = 48;
const NAME_LIMIT: usize = 120;
const ID_LIMIT: usize = 255;

/// The engine supplies the transaction, including for mutations with multiple writes.
pub fn mutate(c: &Connection, input: &Value) -> Result<(), String> {
    match text(input, "op", 30)? {
        "settings" => save_settings(c, input),
        "frame_update" => return update_frame(c, input),
        "theme_save" => save_theme(c, input),
        "theme_review" => themes::review(c, input),
        "photo_date" => set_photo_date(c, input),
        "rule_save" => save_rule(c, input),
        "rule_order" => order_rules(c, input),
        "rule_delete" => delete_rule(c, input),
        "label" => label(c, input),
        "unlabel" => unlabel(c, input),
        "confirm" | "reject" => review_suggestion(c, input),
        "region_add" => add_region(c, input),
        "exclude" => exclude(c, input),
        "photo_theme" => set_photo_theme(c, input),
        _ => Err("Unknown catalog operation".into()),
    }?;
    invalidate_library(c).map_err(db_error)
}

fn invalidate_library(c: &Connection) -> rusqlite::Result<()> {
    // Notify open dashboards immediately. Only some edits get a later worker pass.
    c.execute_batch(
        "DELETE FROM plans;
         UPDATE config SET library_revision=library_revision+1;",
    )
}

const PHOTO_COLUMNS: &str =
    "SELECT id, coalesce(date_override,captured_at) AS captured_at, width, height, excluded,
            filename, embedding IS NOT NULL,
            CASE WHEN date_override IS NOT NULL THEN 'manual'
                 WHEN captured_at IS NOT NULL THEN coalesce(date_source,'legacy') END AS date_source
     FROM photos WHERE available";

pub fn photo(c: &Connection, id: &str) -> Result<Value, String> {
    c.query_row(&format!("{PHOTO_COLUMNS} AND id=?"), [id], |row| {
        read_photo(c, row)
    })
    .optional()
    .map_err(db_error)?
    .ok_or_else(|| PHOTO_NOT_FOUND.into())
}

pub fn photos(
    c: &Connection,
    offset: usize,
    known_total: Option<i64>,
    known_revision: Option<i64>,
) -> Result<Value, String> {
    let offset = i64::try_from(offset).map_err(|_| "Photo offset is too large")?;
    let (photo_total, pending, revision) = c
        .query_row(
            "SELECT count(*), count(*) - count(embedding), (SELECT library_revision FROM config WHERE id=1)
             FROM photos WHERE available",
            [],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?)),
        )
        .map_err(db_error)?;
    let photos = rows(
        c,
        &format!("{PHOTO_COLUMNS} ORDER BY captured_at DESC, id LIMIT ?1 OFFSET ?2"),
        params![PAGE_SIZE, offset],
        |row| read_photo(c, row),
    )?;
    let mut page = json!({"photos": photos, "photo_total": photo_total, "analysis_pending": pending, "library_revision": revision});
    // A correction can shift page boundaries even without changing the photo count.
    if known_total.is_some_and(|known| known != photo_total)
        || known_revision.is_some_and(|known| known != revision)
    {
        page["photo_days"] = Value::Array(photo_days(c)?);
    }
    Ok(page)
}

fn photo_days(c: &Connection) -> Result<Vec<Value>, String> {
    // Match the gallery's captured_at order using the day at the camera, not UTC.
    rows(
        c,
        "SELECT substr(coalesce(date_override,captured_at), 1, 10) AS day, count(*) FROM photos WHERE available
         GROUP BY day ORDER BY day DESC",
        [],
        |row| Ok(json!({"date":row.get::<_, Option<String>>(0)?, "count":row.get::<_, i64>(1)?})),
    )
}

pub fn library(c: &Connection, offset: usize) -> Result<Value, String> {
    let mut catalog = photos(c, offset, None, None)?;
    catalog["photo_days"] = Value::Array(photo_days(c)?);
    let names = rows(
        c,
        "SELECT DISTINCT name FROM labels ORDER BY name COLLATE NOCASE, name",
        [],
        |row| row.get::<_, String>(0),
    )?;
    let examples = rows(
        c,
        &format!(
            "{} SELECT r.kind, l.name, count(DISTINCT r.photo_id) FROM labels l
         JOIN vectors r ON r.id=l.region_id JOIN photos p ON p.id=r.photo_id
         WHERE p.available AND NOT p.excluded AND r.compatible_model IS NOT NULL
         GROUP BY r.kind, l.name",
            subjects::MEMBERS
        ),
        [],
        |row| {
            Ok(
                json!({"kind":row.get::<_, String>(0)?, "name":row.get::<_, String>(1)?, "count":row.get::<_, i64>(2)?}),
            )
        },
    )?;
    let themes = themes::summaries(c).map_err(db_error)?;
    let rules = rows(c, &format!("{RULES} {RULE_ORDER}"), [], read_rule)?;
    let (settings, frame_revision) = c
        .query_row(
            "SELECT timezone, cadence, times, frame_revision, cadence_unit FROM config WHERE id = 1",
            [],
            |row| {
                let settings = json!({
                    "timezone": row.get::<_, String>(0)?,
                    "cadence": row.get::<_, i64>(1)?,
                    "cadence_unit": row.get::<_, String>(4)?,
                    "times": read_json(row, 2)?,
                });
                Ok((settings, row.get::<_, i64>(3)?))
            },
        )
        .map_err(db_error)?;
    catalog["names"] = json!(names);
    catalog["examples"] = Value::Array(examples);
    catalog["themes"] = Value::Array(themes);
    catalog["rules"] = Value::Array(rules);
    catalog["settings"] = settings;
    catalog["frame_revision"] = json!(frame_revision);
    Ok(catalog)
}

fn set_photo_date(c: &Connection, input: &Value) -> Result<(), String> {
    let id = text(input, "photo_id", ID_LIMIT)?;
    let day = match input.get("date") {
        Some(Value::String(day)) => {
            crate::calendar::parse_date(day, false, "photo")?;
            Some(day)
        }
        Some(Value::Null) => None,
        _ => return Err("Choose a photo date".into()),
    };
    // Check both fields: confirming an estimate can leave the displayed day unchanged.
    let previous = c
        .query_row(&format!("{PHOTO_COLUMNS} AND id=?"), [id], |row| {
            Ok((
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(7)?,
            ))
        })
        .optional()
        .map_err(db_error)?;
    let Some((date, source)) = previous else {
        return Err(DATE_CHANGED.into());
    };
    if input.get("previous") != Some(&json!(date))
        || input.get("previous_source") != Some(&json!(source))
    {
        return Err(DATE_CHANGED.into());
    }
    c.execute(
        "UPDATE photos SET date_override=? WHERE id=?",
        params![day, id],
    )
    .map_err(db_error)?;
    Ok(())
}

fn save_settings(c: &Connection, input: &Value) -> Result<(), String> {
    let timezone = text(input, "timezone", NAME_LIMIT)?;
    let zone = parse_timezone(timezone)?;
    let schedule = schedule(input)?;
    let cadence = schedule.cadence.ok_or("Enter a refresh interval")?;
    let times = schedule.times.ok_or("Enter at least one refresh time")?;
    // Intervals such as five hours need a stable phase across midnight and restarts.
    let today = zone.to_datetime(jiff::Timestamp::now()).date().to_string();
    require_change(
        c.execute(
            "UPDATE config SET timezone=?1, cadence=?2, times=?3, cadence_unit=?4,
             hourly_anchor=CASE WHEN ?4='days' THEN NULL
                 WHEN cadence_unit=?4 AND timezone=?1 AND cadence=?2 AND times=?3 THEN hourly_anchor
                 ELSE ?5 END WHERE id=1",
            params![timezone, cadence, times, schedule.unit, today],
        ),
        "Household settings",
    )
}

fn update_frame(c: &Connection, input: &Value) -> Result<(), String> {
    let id = text(input, "id", ID_LIMIT)?;
    let (name, orientation, smart_enhance) = frame_details(input)?;
    let host = optional_text(input, "host", 128)?;
    if let Some(host) = host {
        // A sleeping frame can change leases. Verify the serial on the next live operation.
        crate::device::endpoint(host)?;
    }
    require_change(
        c.execute(
            "UPDATE frames SET name = ?1, orientation = ?2, host = COALESCE(?3, host),
             smart_enhance = COALESCE(?4, smart_enhance) WHERE id = ?5",
            params![name, orientation, host, smart_enhance, id],
        ),
        "Frame",
    )
}

pub(crate) fn frame_details(input: &Value) -> Result<(&str, &str, Option<bool>), String> {
    let name = text(input, "name", NAME_LIMIT)?;
    let smart_enhance = optional_boolean(input, "smart_enhance")?;
    match text(input, "orientation", 10)? {
        orientation @ ("portrait" | "landscape") => Ok((name, orientation, smart_enhance)),
        _ => Err("Orientation must be portrait or landscape".into()),
    }
}

fn save_theme(c: &Connection, input: &Value) -> Result<(), String> {
    let id = optional_integer(input, "id", 1, i64::MAX)?;
    let name = text(input, "name", NAME_LIMIT)?;
    let description = input["description"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("Enter a description for the theme")?;
    if description.chars().count() > 1_000
        || description
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    {
        return Err(
            "Description must be at most 1000 characters and contain no unprintable characters"
                .into(),
        );
    }
    if c.query_row(
        "SELECT EXISTS(SELECT 1 FROM themes WHERE name = ?1 COLLATE NOCASE AND id IS NOT ?2)",
        params![name, id],
        |row| row.get::<_, bool>(0),
    )
    .map_err(db_error)?
    {
        return Err("A theme with that name already exists".into());
    }

    let Some(id) = id else {
        return c
            .execute(
                "INSERT INTO themes (name, description) VALUES (?1, ?2)",
                params![name, description],
            )
            .map(|_| ())
            .map_err(db_error);
    };
    let (old_name, old_description): (String, String) = c
        .query_row(
            "SELECT name, description FROM themes WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(db_error)?
        .ok_or("Theme not found")?;
    c.execute(
        "UPDATE themes SET name = ?1, description = ?2 WHERE id = ?3",
        params![name, description, id],
    )
    .map_err(db_error)?;
    // The worker embeds the description, not the display name.
    if old_description.trim() != description {
        c.execute("DELETE FROM theme_scores WHERE theme_id = ?1", [id])
            .map_err(db_error)?;
    }
    if old_name != name {
        rename_theme_references(c, &old_name, name)?;
    }
    Ok(())
}

const RULES: &str = "SELECT id, title, kind, start, end, frame_ids, names, themes,
                     cadence, times, cadence_unit FROM rules";
// Keep the effective order of existing rules, including ties, without exposing priority.
pub(crate) const RULE_ORDER: &str = "ORDER BY priority DESC, id";

fn check_rule(c: &Connection, id: i64, previous: &Value) -> Result<(), String> {
    // Subject and theme renames can rewrite filters while the editor is open.
    let current = c
        .query_row(&format!("{RULES} WHERE id=?"), [id], read_rule)
        .optional()
        .map_err(db_error)?;
    if current.as_ref() != Some(previous) {
        return Err(RULE_CHANGED.into());
    }
    Ok(())
}

fn save_rule(c: &Connection, input: &Value) -> Result<(), String> {
    let id = optional_integer(input, "id", 1, i64::MAX)?;
    if let Some(id) = id {
        check_rule(c, id, &input["previous"])?;
    }
    let title = text(input, "title", NAME_LIMIT)?;
    let kind = text(input, "kind", 32)?;
    let start = optional_text(input, "start", 10)?;
    let end = optional_text(input, "end", 10)?;
    let (start, end) = RuleDates::parse(kind, start, end)?.storage_dates();
    let frame_ids = string_list(input, "frame_ids", ID_LIMIT)?;
    let names = string_list(input, "names", NAME_LIMIT)?;
    let themes = string_list(input, "themes", NAME_LIMIT)?;
    let schedule = schedule(input)?;
    for id in &frame_ids {
        if !exists(c, "SELECT EXISTS(SELECT 1 FROM frames WHERE id = ?1)", id)? {
            return Err(format!("Frame '{id}' was not found"));
        }
    }
    let frame_ids = json!(frame_ids).to_string();
    let names = json!(names).to_string();
    let themes = json!(themes).to_string();
    let args = params![
        id,
        title,
        kind,
        start,
        end,
        frame_ids,
        names,
        themes,
        schedule.cadence,
        schedule.times,
        schedule.unit
    ];
    let sql = if id.is_some() {
        "UPDATE rules SET title = ?2, kind = ?3, start = ?4, end = ?5, frame_ids = ?6,
         names = ?7, themes = ?8, cadence = ?9, times = ?10, cadence_unit = ?11 WHERE id = ?1"
    } else {
        "INSERT INTO rules (id, title, kind, start, end, frame_ids, names, themes, cadence, times, cadence_unit, priority)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11,
                 (SELECT coalesce(min(priority) - 1, 0) FROM rules))"
    };
    require_change(c.execute(sql, args), "Rule")
}

fn order_rules(c: &Connection, input: &Value) -> Result<(), String> {
    let mut current = rows(
        c,
        &format!("SELECT id FROM rules {RULE_ORDER}"),
        [],
        |row| row.get::<_, i64>(0),
    )?;
    if input["previous"] != json!(current) {
        return Err(RULE_CHANGED.into());
    }
    let mut ids: Vec<i64> = serde_json::from_value(input["ids"].clone())
        .map_err(|_| "Expected a list of special date IDs")?;
    ids.sort_unstable();
    current.sort_unstable();
    if ids != current {
        return Err("Include each special date exactly once".into());
    }
    c.execute(
        "UPDATE rules SET priority = -ordered.key FROM json_each(?1) AS ordered
         WHERE rules.id = ordered.value",
        [input["ids"].to_string()],
    )
    .map(|_| ())
    .map_err(db_error)
}

fn delete_rule(c: &Connection, input: &Value) -> Result<(), String> {
    let id = integer(input, "id", 1, i64::MAX)?;
    check_rule(c, id, &input["previous"])?;
    require_change(c.execute("DELETE FROM rules WHERE id = ?1", [id]), "Rule")
}

fn label(c: &Connection, input: &Value) -> Result<(), String> {
    save_label(c, region_id(c, input)?, text(input, "name", NAME_LIMIT)?)
}

fn unlabel(c: &Connection, input: &Value) -> Result<(), String> {
    let id = region_id(c, input)?;
    let previous: Option<String> = c
        .query_row(
            "DELETE FROM labels WHERE region_id = ?1 RETURNING name",
            [id],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_error)?;
    if exists(
        c,
        "SELECT EXISTS(SELECT 1 FROM regions WHERE id = ?1 AND model = 'manual')",
        id,
    )? {
        // Removing a competing drawing can resolve who owns the face.
        c.execute(
            "UPDATE regions AS r SET manual_model=NULL,manual_conflict=0 FROM regions d
             WHERE d.id=?1 AND r.photo_id=d.photo_id AND r.kind=d.kind AND r.id<>d.id
               AND r.model='manual' AND r.manual_conflict
               AND r.x<d.x+d.w AND d.x<r.x+r.w AND r.y<d.y+d.h AND d.y<r.y+r.h",
            [id],
        )
        .map_err(db_error)?;
        // A drawing can also veto a cat head. Retry only misses in this photo.
        c.execute(
            "UPDATE regions SET cat_head=NULL WHERE kind='cat' AND model<>'manual'
             AND cat_head='null' AND photo_id=(SELECT photo_id FROM regions WHERE id=?1)",
            [id],
        )
        .map_err(db_error)?;
        c.execute("DELETE FROM rejections WHERE region_id = ?1", [id])
            .map_err(db_error)?;
        c.execute("DELETE FROM regions WHERE id = ?1", [id])
            .map_err(db_error)?;
    } else if let Some(name) = previous {
        reject_name(c, id, &name)?;
    }
    Ok(())
}

fn review_suggestion(c: &Connection, input: &Value) -> Result<(), String> {
    let id = region_id(c, input)?;
    let name = text(input, "name", NAME_LIMIT)?;
    let current: bool = c.query_row(
        &format!("{} SELECT EXISTS(SELECT 1 FROM members WHERE id=? AND suggestion=? COLLATE NOCASE)", subjects::MEMBERS),
        [id, name], |row| row.get(0),
    ).map_err(db_error)?;
    if !current {
        return Err("This suggestion changed. Reopen the photo to review it.".into());
    }
    if input["op"] == "confirm" {
        save_label(c, id, name)
    } else {
        reject_name(c, id, name)
    }
}

fn reject_name(c: &Connection, id: &str, name: &str) -> Result<(), String> {
    c.execute(
        "INSERT INTO rejections (region_id, name) VALUES (?1, ?2) ON CONFLICT DO NOTHING",
        params![id, name],
    )
    .map_err(db_error)?;
    c.execute(
        "UPDATE regions SET suggested_name = NULL WHERE id = ?1 AND suggested_name = ?2 COLLATE NOCASE",
        params![id, name],
    )
    .map(|_| ())
    .map_err(db_error)
}

fn add_region(c: &Connection, input: &Value) -> Result<(), String> {
    let photo_id = text(input, "photo_id", ID_LIMIT)?;
    let kind = text(input, "kind", 12)?;
    if !matches!(kind, "person" | "cat") {
        return Err("Region kind must be person or cat".into());
    }
    let x = coordinate(input, "x")?;
    let y = coordinate(input, "y")?;
    let w = coordinate(input, "w")?;
    let h = coordinate(input, "h")?;
    if x == 1.0
        || y == 1.0
        || w <= 0.0
        || h <= 0.0
        || x + w > 1.0 + f64::EPSILON
        || y + h > 1.0 + f64::EPSILON
    {
        return Err("Draw a nonempty region within the photo".into());
    }
    let name = text(input, "name", NAME_LIMIT)?;
    if !exists(
        c,
        "SELECT EXISTS(SELECT 1 FROM photos WHERE id = ?1 AND available)",
        photo_id,
    )? {
        return Err("Photo is no longer available".into());
    }
    let id = Uuid::new_v4().to_string();
    c.execute(
        "INSERT INTO regions (id, photo_id, kind, x, y, w, h, model)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'manual')",
        params![id, photo_id, kind, x, y, w.min(1.0 - x), h.min(1.0 - y)],
    )
    .map_err(db_error)?;
    save_label(c, &id, name)
}

fn exclude(c: &Connection, input: &Value) -> Result<(), String> {
    let id = text(input, "photo_id", ID_LIMIT)?;
    let excluded = boolean(input, "excluded")?;
    require_change(
        c.execute(
            "UPDATE photos SET excluded = ?1 WHERE id = ?2 AND available",
            params![excluded, id],
        ),
        "Photo",
    )
}

fn set_photo_theme(c: &Connection, input: &Value) -> Result<(), String> {
    let id = text(input, "photo_id", ID_LIMIT)?;
    let name = text(input, "name", NAME_LIMIT)?;
    if !exists(
        c,
        "SELECT EXISTS(SELECT 1 FROM photos WHERE id = ?1 AND available)",
        id,
    )? {
        return Err(PHOTO_NOT_FOUND.into());
    }
    if input.get("enabled") == Some(&Value::Null) {
        let previous = boolean(input, "previous")?;
        // Unlike bulk theme review, Photos can reset an override on an excluded photo.
        let deleted = c
            .execute(
                "DELETE FROM photo_themes WHERE photo_id=?1 AND name=?2 AND enabled=?3",
                params![id, name, previous],
            )
            .map_err(db_error)?;
        if deleted == 0 {
            return Err(
                "This photo’s theme decision changed. Reopen the photo to review it.".into(),
            );
        }
        return Ok(());
    }
    let enabled = boolean(input, "enabled")?;
    c.execute(
        "INSERT INTO photo_themes (photo_id, name, enabled) VALUES (?1, ?2, ?3)
         ON CONFLICT (photo_id, name) DO UPDATE SET enabled = excluded.enabled",
        params![id, name, enabled],
    )
    .map(|_| ())
    .map_err(db_error)
}

fn rename_theme_references(c: &Connection, old: &str, new: &str) -> Result<(), String> {
    // If both names already have a manual override, preserve the destination decision.
    c.execute(
        "UPDATE OR IGNORE photo_themes SET name = ?2 WHERE name = ?1 COLLATE NOCASE",
        params![old, new],
    )
    .map_err(db_error)?;
    if !old.eq_ignore_ascii_case(new) {
        c.execute(
            "DELETE FROM photo_themes WHERE name = ?1 COLLATE NOCASE",
            [old],
        )
        .map_err(db_error)?;
    }
    c.execute(
        "UPDATE rules SET themes = (SELECT json_group_array(name) FROM (
             SELECT DISTINCT CASE WHEN value = ?1 COLLATE NOCASE THEN ?2 ELSE value END AS name
             FROM json_each(rules.themes)))
         WHERE EXISTS(SELECT 1 FROM json_each(rules.themes) WHERE value = ?1 COLLATE NOCASE)",
        params![old, new],
    )
    .map(|_| ())
    .map_err(db_error)
}

fn save_label(c: &Connection, id: &str, name: &str) -> Result<(), String> {
    c.execute(
        "UPDATE regions SET suggested_name=NULL,cluster_id=NULL WHERE id=?",
        [id],
    )
    .map_err(db_error)?;
    c.execute(
        "INSERT INTO labels (region_id, name) VALUES (?1, ?2)
         ON CONFLICT (region_id) DO UPDATE SET name = excluded.name",
        params![id, name],
    )
    .map(|_| ())
    .map_err(db_error)
}

fn read_photo(c: &Connection, row: &Row<'_>) -> rusqlite::Result<Value> {
    let id = row.get::<_, String>(0)?;
    let regions = read_regions(c, &id)?;
    let themes = read_photo_themes(c, &id)?;
    Ok(json!({
        "id": id,
        "captured_at": row.get::<_, Option<String>>(1)?,
        "date_source": row.get::<_, Option<String>>(7)?,
        "width": row.get::<_, i64>(2)?,
        "height": row.get::<_, i64>(3)?,
        "excluded": row.get::<_, bool>(4)?,
        "filename": row.get::<_, Option<String>>(5)?,
        "analyzed": row.get::<_, bool>(6)?,
        "regions": regions,
        "themes": themes,
    }))
}

fn read_regions(c: &Connection, photo_id: &str) -> rusqlite::Result<Vec<Value>> {
    let mut statement = c.prepare_cached(&format!(
        "{} SELECT id,kind,x,y,w,h,label,suggestion,manual,recognizable,body_only,background,labelable,
                   recognition_pending,manual_conflict,cat_head
         FROM appearances WHERE photo_id=? ORDER BY y,x,id",
        subjects::MEMBERS
    ))?;
    statement
        .query_map([photo_id], |row| {
            let CropRect { x, y, w, h } = display_rect(row)?;
            Ok(json!({
                "id": row.get::<_, String>(0)?,
                "kind": row.get::<_, String>(1)?,
                "x": x, "y": y, "w": w, "h": h,
                "label": row.get::<_, Option<String>>(6)?,
                "suggested_name": row.get::<_, Option<String>>(7)?,
                "manual": row.get::<_, bool>(8)?,
                "recognizable": row.get::<_, bool>(9)?,
                "body_only": row.get::<_, bool>(10)?,
                "background": row.get::<_, bool>(11)?,
                "labelable": row.get::<_, bool>(12)?,
                "recognition_pending": row.get::<_, bool>(13)?,
                "manual_conflict": row.get::<_, bool>(14)?,
            }))
        })?
        .collect()
}

// Resolve manual and automatic themes for requested(id). Photos and thumbnail
// badges share this so a manual veto or confirmation always wins in both.
const PHOTO_THEME_ROWS: &str = "
    SELECT m.photo_id,coalesce(t.name,m.name) AS name,m.enabled,1 AS manual
    FROM requested p CROSS JOIN photo_themes m ON m.photo_id=p.id
    LEFT JOIN themes t ON t.name=m.name COLLATE NOCASE
    UNION ALL
    SELECT s.photo_id,t.name,1,0
    FROM requested p CROSS JOIN theme_scores s ON s.photo_id=p.id
    JOIN themes t ON t.id=s.theme_id WHERE s.score>=?2 AND NOT EXISTS (
        SELECT 1 FROM photo_themes m WHERE m.photo_id=s.photo_id AND m.name=t.name COLLATE NOCASE
    )";

// Join these counts to the ordered results. Callers supply one requested row
// per photo and bind ?2 to THEME_FLOOR, as in Photos.
fn thumbnail_badges_sql() -> String {
    format!(
        "named AS (
            SELECT a.photo_id,count(*) FILTER (WHERE a.kind='person') AS people,
                   count(*) FILTER (WHERE a.kind='cat') AS cats
            FROM requested p CROSS JOIN appearances a ON a.photo_id=p.id
            WHERE a.labelable AND a.label<>'' GROUP BY a.photo_id
        ), effective_themes AS ({PHOTO_THEME_ROWS}), enabled AS (
            SELECT photo_id,count(*) AS themes FROM effective_themes WHERE enabled GROUP BY photo_id
        ), badges AS (
            SELECT p.*,coalesce(n.people,0) AS people,coalesce(n.cats,0) AS cats,coalesce(e.themes,0) AS themes
            FROM requested p LEFT JOIN named n ON n.photo_id=p.id LEFT JOIN enabled e ON e.photo_id=p.id
        )"
    )
}

fn read_photo_themes(c: &Connection, photo_id: &str) -> rusqlite::Result<Vec<Value>> {
    let mut statement = c.prepare_cached(&format!(
        "WITH requested(id) AS (VALUES (?1)), effective_themes AS ({PHOTO_THEME_ROWS})
         SELECT name,enabled,manual FROM effective_themes ORDER BY name COLLATE NOCASE"
    ))?;
    statement
        .query_map(params![photo_id, crate::selection::THEME_FLOOR], |row| {
            Ok(json!({
                "name": row.get::<_, String>(0)?,
                "enabled": row.get::<_, bool>(1)?,
                "manual": row.get::<_, bool>(2)?,
            }))
        })?
        .collect()
}

fn read_rule(row: &Row<'_>) -> rusqlite::Result<Value> {
    Ok(json!({
        "id": row.get::<_, i64>(0)?,
        "title": row.get::<_, String>(1)?,
        "kind": row.get::<_, String>(2)?,
        "start": row.get::<_, Option<String>>(3)?,
        "end": row.get::<_, Option<String>>(4)?,
        "frame_ids": read_json(row, 5)?,
        "names": read_json(row, 6)?,
        "themes": read_json(row, 7)?,
        "cadence": row.get::<_, Option<i64>>(8)?,
        "cadence_unit": row.get::<_, String>(10)?,
        "times": read_json(row, 9)?,
    }))
}

struct ScheduleInput<'a> {
    cadence: Option<i64>,
    unit: &'a str,
    times: Option<String>,
}

fn schedule(input: &Value) -> Result<ScheduleInput<'_>, String> {
    let unit = match input.get("cadence_unit") {
        None => "days",
        Some(value) => value.as_str().ok_or("Choose days or hours")?,
    };
    let cadence = match &input["cadence"] {
        Value::Null => None,
        number => Some(number.as_i64().ok_or("Enter a whole refresh interval")?),
    };
    let times = if input["times"].is_null() {
        None
    } else {
        let mut times = string_list(input, "times", 5)?;
        parse_times(&times)?;
        times.sort_unstable();
        times.dedup();
        Some(times)
    };
    Cadence::parse(cadence, unit, times.as_ref().map_or(0, Vec::len))?;
    Ok(ScheduleInput {
        cadence,
        unit,
        times: times.map(|times| json!(times).to_string()),
    })
}

fn string_list<'a>(input: &'a Value, key: &str, max_length: usize) -> Result<Vec<&'a str>, String> {
    let values = input[key]
        .as_array()
        .ok_or_else(|| format!("{key} must be a list"))?;
    if values.len() > 1_440 {
        return Err(format!("{key} has too many entries"));
    }
    values
        .iter()
        .map(|value| checked_text(value, key, max_length))
        .collect()
}

pub(crate) fn text<'a>(input: &'a Value, key: &str, max_length: usize) -> Result<&'a str, String> {
    checked_text(&input[key], key, max_length)
}

fn optional_text<'a>(
    input: &'a Value,
    key: &str,
    max_length: usize,
) -> Result<Option<&'a str>, String> {
    if input[key].is_null() {
        Ok(None)
    } else {
        text(input, key, max_length).map(Some)
    }
}

fn checked_text<'a>(value: &'a Value, key: &str, max_length: usize) -> Result<&'a str, String> {
    let value = value
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("{key} must be nonempty text"))?;
    if value.chars().count() > max_length || value.chars().any(char::is_control) {
        return Err(format!(
            "{key} must be at most {max_length} characters and contain no control characters"
        ));
    }
    Ok(value)
}

fn integer(input: &Value, key: &str, min: i64, max: i64) -> Result<i64, String> {
    input[key]
        .as_i64()
        .filter(|value| (min..=max).contains(value))
        .ok_or_else(|| format!("{key} must be a whole number between {min} and {max}"))
}

fn optional_integer(input: &Value, key: &str, min: i64, max: i64) -> Result<Option<i64>, String> {
    if input[key].is_null() {
        Ok(None)
    } else {
        integer(input, key, min, max).map(Some)
    }
}

pub(crate) fn optional_boolean(input: &Value, key: &str) -> Result<Option<bool>, String> {
    input.get(key).map(|_| boolean(input, key)).transpose()
}

fn boolean(input: &Value, key: &str) -> Result<bool, String> {
    input[key]
        .as_bool()
        .ok_or_else(|| format!("{key} must be true or false"))
}

fn coordinate(input: &Value, key: &str) -> Result<f64, String> {
    input[key]
        .as_f64()
        .filter(|value| (0.0..=1.0).contains(value))
        .ok_or_else(|| format!("{key} must be a number between 0 and 1"))
}

fn region_id<'a>(c: &Connection, input: &'a Value) -> Result<&'a str, String> {
    let id = text(input, "region_id", ID_LIMIT)?;
    if !exists(
        c,
        &format!(
            "{} SELECT EXISTS(SELECT 1 FROM members WHERE id=?1)",
            subjects::MEMBERS
        ),
        id,
    )? {
        return Err("This region is no longer available for labeling.".into());
    }
    Ok(id)
}

fn exists(c: &Connection, sql: &str, id: &str) -> Result<bool, String> {
    c.query_row(sql, [id], |row| row.get(0)).map_err(db_error)
}

fn require_change(result: rusqlite::Result<usize>, item: &str) -> Result<(), String> {
    if result.map_err(db_error)? == 0 {
        return Err(format!("{item} not found"));
    }
    Ok(())
}

fn rows<T>(
    c: &Connection,
    sql: &str,
    params: impl Params,
    map: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>, String> {
    let mut statement = c.prepare_cached(sql).map_err(db_error)?;
    statement
        .query_map(params, map)
        .map_err(db_error)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_error)
}

pub(crate) fn read_json(row: &Row<'_>, index: usize) -> rusqlite::Result<Value> {
    row.get::<_, Option<String>>(index)?
        .map_or(Ok(Value::Null), |raw| {
            serde_json::from_str(&raw).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(index, Type::Text, Box::new(error))
            })
        })
}

fn db_error(error: rusqlite::Error) -> String {
    format!("Catalog database: {error}")
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn settings_validate_timezone_cadence_and_times_before_writing() -> TestResult {
        let c = db()?;
        let valid = json!({"op":"settings", "timezone":"Europe/Lisbon", "cadence":2,
            "times":["18:30", "09:00", "18:30"]});
        mutate(&c, &valid)?;
        for (field, value) in [
            ("timezone", json!("Europe/Atlantis")),
            ("cadence", json!(0)),
            ("cadence", json!("2")),
            ("cadence_unit", json!("weeks")),
            ("cadence_unit", json!("hours")), // More than one start time.
            ("times", json!(["24:00"])),
            ("times", json!(["9:00"])),
            ("times", json!([])),
        ] {
            let mut invalid = valid.clone();
            invalid[field] = value;
            assert!(mutate(&c, &invalid).is_err(), "accepted {invalid}");
        }
        assert_eq!(
            library(&c, 0)?["settings"],
            json!({"timezone":"Europe/Lisbon",
            "cadence":2, "cadence_unit":"days", "times":["09:00", "18:30"]})
        );
        Ok(())
    }

    #[test]
    fn hourly_schedules_need_a_whole_interval_and_one_start_time() -> TestResult {
        let db = db()?;
        let mut settings = json!({"op":"settings", "timezone":"UTC", "cadence_unit":"hours",
            "times":["08:30"]});
        for invalid in [json!(null), json!(0), json!(1.5), json!(25)] {
            settings["cadence"] = invalid;
            assert!(mutate(&db, &settings).is_err());
        }
        settings["cadence"] = json!(1);
        mutate(&db, &settings)?;
        let saved = library(&db, 0)?;
        assert_eq!(saved["settings"]["cadence_unit"], "hours");
        assert_eq!(saved["settings"]["cadence"], 1);
        Ok(())
    }

    #[test]
    fn edits_frame_address_without_replacing_registration_or_wake() -> TestResult {
        let c = db()?;
        c.execute(
            "INSERT INTO frames (id, host, name, orientation, width, height, token, next_wake)
             VALUES ('serial', '192.168.1.40', 'Canvas', 'portrait', 480, 800, 'existing-token', '2026-06-24T08:00:00Z')",
            [],
        )?;
        let mut input =
            json!({"op":"frame_update", "id":"serial", "name":"  ", "orientation":"landscape"});
        assert!(mutate(&c, &input).is_err());
        input["name"] = json!(" Kitchen ");
        input["orientation"] = json!("square");
        assert!(mutate(&c, &input).is_err());
        input["orientation"] = json!("landscape");
        input["host"] = json!("127.0.0.1");
        assert!(mutate(&c, &input).is_err());
        input["host"] = json!(" 192.168.1.55 ");
        for invalid in [json!(null), json!(1), json!("false")] {
            input["smart_enhance"] = invalid;
            assert!(mutate(&c, &input).is_err(), "accepted {input}");
        }
        input["smart_enhance"] = json!(true);
        mutate(&c, &input)?;
        // A label edit from another open tab must not reset the address or enhancement.
        mutate(
            &c,
            &json!({"op":"frame_update", "id":"serial", "name":"Den", "orientation":"landscape"}),
        )?;
        let frame = c.query_row(
            "SELECT json_array(name,orientation,host,width,height,token,next_wake,smart_enhance) FROM frames WHERE id='serial'",
            [], |row| read_json(row, 0),
        )?;
        assert_eq!(
            frame,
            json!([
                "Den",
                "landscape",
                "192.168.1.55",
                480,
                800,
                "existing-token",
                "2026-06-24T08:00:00Z",
                1
            ])
        );
        Ok(())
    }

    #[test]
    fn calendar_validates_dates_and_round_trips_rule_identity() -> TestResult {
        let c = db()?;
        let mut rule = json!({"op":"rule_save", "title":"Birthday", "kind":"once", "start":"2025-02-29",
            "end":null, "frame_ids":[], "names":["Mittens"], "themes":[],
            "cadence":null, "times":null});
        assert!(mutate(&c, &rule).is_err());
        rule["start"] = json!("2026-03-01");
        rule["end"] = json!("2026-02-28");
        assert_eq!(
            mutate(&c, &rule),
            Err("End date must be on or after the start date".into())
        );
        rule["kind"] = json!("annual");
        rule["start"] = json!("2000-02-29");
        rule["end"] = json!("03-01");
        rule["frame_ids"] = json!(["no-such-frame"]);
        assert!(mutate(&c, &rule).is_err());
        rule["frame_ids"] = json!([]);
        assert_eq!(library(&c, 0)?["rules"], json!([]));
        mutate(&c, &rule)?;
        let saved = library(&c, 0)?["rules"][0].clone();
        assert_eq!(saved["start"], "02-29");
        assert_eq!(saved["end"], "03-01");
        assert_eq!(saved["names"], json!(["Mittens"]));
        assert!(saved.get("priority").is_none());
        let id = saved["id"].as_i64().ok_or("expected integer rule ID")?;
        rule["id"] = json!(id);
        rule["previous"] = saved;
        rule["kind"] = json!("easter");
        assert!(mutate(&c, &rule).is_err());
        rule["start"] = Value::Null;
        rule["end"] = Value::Null;
        rule["cadence_unit"] = json!("hours");
        rule["cadence"] = json!(3);
        assert!(mutate(&c, &rule).is_err());
        rule["times"] = json!(["08:00"]);
        mutate(&c, &rule)?;
        let updated = library(&c, 0)?["rules"][0].clone();
        assert_eq!(updated["id"], id);
        assert_eq!(updated["kind"], "easter");
        assert_eq!(updated["cadence_unit"], "hours");
        assert_eq!(updated["cadence"], 3);
        assert!(updated["start"].is_null());
        rule["title"] = json!("Stale edit");
        assert_eq!(mutate(&c, &rule), Err(RULE_CHANGED.into()));
        let delete = json!({"op":"rule_delete", "id":id, "previous":updated});
        mutate(&c, &delete)?;
        assert_eq!(library(&c, 0)?["rules"], json!([]));
        assert!(mutate(&c, &delete).is_err());
        Ok(())
    }

    #[test]
    fn saving_rules_appends_new_ones_and_keeps_edit_positions() -> TestResult {
        let c = db()?;
        let mut rule = json!({"op":"rule_save", "title":"First", "kind":"annual",
            "start":"06-24", "frame_ids":[], "names":[], "themes":[]});
        mutate(&c, &rule)?;
        rule["title"] = json!("Second");
        mutate(&c, &rule)?;
        let previous = library(&c, 0)?["rules"][0].clone();
        mutate(
            &c,
            &json!({"op":"rule_order", "previous":[1,2], "ids":[2,1]}),
        )?;
        rule["title"] = json!("Third");
        mutate(&c, &rule)?;
        rule["id"] = json!(1);
        rule["previous"] = previous;
        rule["title"] = json!("Renamed");
        mutate(&c, &rule)?;
        let state = library(&c, 0)?;
        assert_eq!(state["rules"][0]["title"], "Second");
        assert_eq!(state["rules"][1]["title"], "Renamed");
        assert_eq!(state["rules"][2]["title"], "Third");
        Ok(())
    }

    #[test]
    fn background_detections_are_visible_only_on_the_photo_and_cannot_be_named() -> TestResult {
        let c = db()?;
        insert_photo(&c, "group", true)?;
        c.execute_batch(
            "INSERT INTO regions(id,photo_id,kind,x,y,w,h,model) VALUES
             ('far','group','person',0,0,.03125,.0625,'yunet23-sface21:v1'),
             ('friend','group','person',.2,0,.04,.06,'yunet23:v3'),
             ('body','group','person',.4,0,.09,.2,'yolox22-person:v3'),
             ('drawn','group','person',.6,0,.01,.01,'manual'),
             ('cat','group','cat',.8,0,.01,.01,'yolox22-pet-small-9dd4c91:v1');",
        )?;
        // Both similarly small faces count, even with a larger body in the photo.
        assert_eq!(subjects::detail(&c, "far")?["members"][0]["id"], "far");
        c.execute_batch(
            "INSERT INTO regions(id,photo_id,kind,x,y,w,h,model)
             VALUES('near','group','person',.1,.4,.0625,.125,'yunet23:v3');",
        )?;
        let group = photo(&c, "group")?;
        let regions = group["regions"].as_array().ok_or("expected regions")?;
        assert_eq!(regions.len(), 6);
        for region in regions {
            let id = region["id"].as_str().ok_or("expected id")?;
            let background = matches!(id, "far" | "body");
            assert_eq!(region["background"], background);
            assert_eq!(subjects::detail(&c, id).is_err(), background);
            let label = json!({"op":"label", "region_id":id, "name":id});
            assert_eq!(mutate(&c, &label).is_err(), background);
        }
        Ok(())
    }

    #[test]
    fn a_body_without_a_face_does_not_prompt_for_a_name() -> TestResult {
        let c = db()?;
        insert_photo(&c, "crowd", true)?;
        c.execute_batch(
            "INSERT INTO regions(id,photo_id,kind,x,y,w,h,model) VALUES
             ('walker','crowd','person',0,0,.4,.9,'yolox22-person:v3'),
             ('known','crowd','person',.4,0,.4,.7,'yolox22-person:v2'),
             ('face','crowd','person',.8,.1,.15,.2,'yunet23:v3');
             INSERT INTO labels VALUES('known','Fern');",
        )?;
        let regions = read_regions(&c, "crowd")?;
        assert_eq!(regions[0]["background"], false);
        assert_eq!(regions[0]["labelable"], false);
        assert_eq!(regions[1]["labelable"], true);
        assert_eq!(regions[2]["labelable"], true); // A face can be visible without an embedding.
        assert!(subjects::detail(&c, "walker").is_err());
        let label = json!({"op":"label", "region_id":"walker", "name":"Rose"});
        assert!(mutate(&c, &label).is_err());
        assert_eq!(
            subjects::detail(&c, "known")?["members"][0]["body_only"],
            true
        );
        mutate(&c, &json!({"op":"unlabel", "region_id":"known"}))?;
        assert!(subjects::detail(&c, "known").is_err());
        c.execute(
            "UPDATE regions SET model='yunet23:v3' WHERE id='walker'",
            [],
        )?;
        mutate(&c, &label)?;
        Ok(())
    }

    #[test]
    fn confirmed_labels_and_suggestion_rejections_are_independent() -> TestResult {
        let c = db()?;
        insert_photo(&c, "cat", true)?;
        c.execute(
            "INSERT INTO regions (id, photo_id, kind, x, y, w, h, model, suggested_name, embedding)
             VALUES ('detected', 'cat', 'cat', 0, 0, 0.3, 0.3, 'pet-test', 'Mittens', x'01')",
            [],
        )?;
        for id in ["example1", "example2"] {
            insert_photo(&c, id, true)?;
            c.execute(
                "INSERT INTO regions(id,photo_id,kind,x,y,w,h,model,embedding)
                       VALUES(?1,?1,'cat',0,0,.3,.3,'pet-test',x'01')",
                [id],
            )?;
            save_label(&c, id, "Mittens")?;
        }
        let reject = json!({"op":"reject", "region_id":"detected", "name":"Mittens"});
        let same_photo = c.unchecked_transaction()?;
        same_photo.execute(
            "UPDATE regions SET photo_id='example1' WHERE id='detected'",
            [],
        )?;
        assert!(mutate(&same_photo, &reject).is_err());
        same_photo.rollback()?;
        mutate(&c, &reject)?;
        c.execute("DELETE FROM labels WHERE name='Mittens'", [])?;
        mutate(
            &c,
            &json!({"op":"label", "region_id":"detected", "name":"Tofu"}),
        )?;
        assert!(mutate(&c, &reject).is_err());
        assert!(
            mutate(
                &c,
                &json!({"op":"confirm", "region_id":"detected", "name":"Mittens"})
            )
            .is_err()
        );
        let mut add = json!({"op":"region_add", "photo_id":"cat", "kind":"cat", "name":"Pip",
            "x":0.6, "y":0.6, "w":0.5, "h":0.4});
        assert!(mutate(&c, &add).is_err());
        add["w"] = json!(0.4);
        mutate(&c, &add)?;
        let page = library(&c, 0)?;
        let regions = page["photos"][0]["regions"]
            .as_array()
            .ok_or("expected regions")?;
        assert_eq!(regions.len(), 2);
        assert_eq!(regions[0]["id"], "detected");
        assert_eq!(regions[0]["label"], "Tofu");
        assert!(regions[0]["suggested_name"].is_null());
        assert_eq!(regions[1]["kind"], "cat");
        assert_eq!(regions[1]["label"], "Pip");
        assert_eq!(page["names"], json!(["Pip", "Tofu"]));

        mutate(
            &c,
            &json!({"op":"rule_save", "title":"Tofu's birthday", "kind":"annual",
            "start":"06-24", "frame_ids":[], "names":["Tofu"], "themes":[]}),
        )?;
        let slots = [("hall".to_owned(), "2026-06-24T08:00:00Z".parse()?)];
        assert_eq!(
            crate::selection::plan(&c, &slots)?["hall"]
                .photo_id
                .as_deref(),
            Some("cat")
        );
        let unlabel = json!({"op":"unlabel", "region_id":"detected"});
        mutate(&c, &unlabel)?;
        mutate(&c, &unlabel)?;
        assert!(
            crate::selection::plan(&c, &slots)?["hall"]
                .photo_id
                .is_none()
        );

        // Neither the old rejected suggestion nor the withdrawn confirmation should reappear.
        for name in ["Mittens", "Tofu"] {
            c.execute(
                "UPDATE regions SET suggested_name = ?1 WHERE id = 'detected'",
                [name],
            )?;
            let page = library(&c, 0)?;
            assert_eq!(page["names"], json!(["Pip"]));
            let regions = &page["photos"][0]["regions"];
            assert_eq!(regions[0]["id"], "detected");
            assert!(regions[0]["label"].is_null());
            assert!(regions[0]["suggested_name"].is_null());
            assert_eq!(regions[1]["label"], "Pip");
        }
        assert_eq!(regions[1]["manual"], true);
        c.execute("UPDATE regions SET cat_head='null' WHERE id='detected'", [])?;
        mutate(&c, &json!({"op":"unlabel", "region_id":regions[1]["id"]}))?;
        assert!(exists(
            &c,
            "SELECT EXISTS(SELECT 1 FROM regions WHERE id=?1 AND cat_head IS NULL)",
            "detected",
        )?);
        let remaining = read_regions(&c, "cat")?;
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0]["id"], "detected");
        Ok(())
    }

    #[test]
    fn removing_an_overlapping_drawing_retries_only_the_disputed_face() -> TestResult {
        let c = db()?;
        insert_photo(&c, "photo", true)?;
        c.execute_batch(
            "INSERT INTO regions(id,photo_id,kind,x,y,w,h,model,manual_conflict,manual_model) VALUES
             ('a','photo','person',0,.1,.3,.3,'manual',1,'attempted'),
             ('b','photo','person',.1,.1,.3,.3,'manual',1,'attempted'),
             ('c','photo','person',.6,.1,.3,.3,'manual',1,'attempted');
             INSERT INTO labels VALUES ('a','Ana'),('b','Bea'),('c','Cleo');",
        )?;
        mutate(&c, &json!({"op":"unlabel", "region_id":"a"}))?;
        let boxes = read_regions(&c, "photo")?;
        assert_eq!(boxes.len(), 2);
        assert_eq!(boxes[0]["recognition_pending"], true);
        assert_eq!(boxes[0]["manual_conflict"], false);
        assert_eq!(boxes[1]["manual_conflict"], true);
        Ok(())
    }

    #[test]
    fn drawn_cat_can_support_a_suggestion_once_recognized() -> TestResult {
        let c = db()?;
        let model = "yolox22-pet-small-9dd4c91:v1";
        let mut embedding = [0; 2048];
        embedding[..4].copy_from_slice(&1f32.to_le_bytes());
        for id in ["query", "example", "drawn"] {
            insert_photo(&c, id, true)?;
        }
        c.execute(
            "INSERT INTO regions(id,photo_id,kind,x,y,w,h,model,embedding)
             SELECT id,id,'cat',0,0,.2,.3,?1,?2 FROM photos WHERE id<>'drawn'",
            params![model, embedding.as_slice()],
        )?;
        save_label(&c, "example", "Mittens")?;
        c.execute(
            "UPDATE regions SET suggested_name='Mittens' WHERE id='query'",
            [],
        )?;
        mutate(
            &c,
            &json!({"op":"region_add", "photo_id":"drawn", "kind":"cat", "name":"MITTENS",
            "x":0.6, "y":0.6, "w":0.3, "h":0.2}),
        )?;
        let drawn = &photo(&c, "drawn")?["regions"][0];
        let id = drawn["id"].as_str().ok_or("expected region id")?;
        assert_eq!(drawn["recognition_pending"], true);
        assert_eq!(drawn["recognizable"], false);
        assert!(photo(&c, "query")?["regions"][0]["suggested_name"].is_null());

        c.execute("UPDATE regions SET manual_model=? WHERE id=?", [model, id])?;
        let miss = &photo(&c, "drawn")?["regions"][0];
        assert_eq!(miss["recognition_pending"], false);
        assert_eq!(miss["manual_conflict"], false);
        assert_eq!(miss["recognizable"], false);
        assert!(photo(&c, "query")?["regions"][0]["suggested_name"].is_null());

        c.execute(
            "UPDATE regions SET embedding=? WHERE id=?",
            params![embedding.as_slice(), id],
        )?;
        let recognized = &photo(&c, "drawn")?["regions"][0];
        let mut expected = drawn.clone();
        expected["recognition_pending"] = json!(false);
        expected["recognizable"] = json!(true);
        assert_eq!(recognized, &expected); // Preserve provenance and the drawn geometry.
        assert_eq!(
            photo(&c, "query")?["regions"][0]["suggested_name"],
            "Mittens"
        );
        assert_eq!(library(&c, 0)?["examples"][0]["count"], 2);

        for change in [
            "UPDATE regions SET manual_model='obsolete' WHERE id=?1",
            "UPDATE regions SET embedding=x'01' WHERE id=?1",
            "UPDATE regions SET photo_id='example' WHERE id=?1",
            "UPDATE regions SET photo_id='query' WHERE id=?1",
            "DELETE FROM labels WHERE region_id=?1",
            "UPDATE photos SET excluded=1 WHERE id=(SELECT photo_id FROM regions WHERE id=?1)",
            "INSERT INTO subject_separations VALUES('query','apart',0),(?1,'apart',1)",
        ] {
            let tx = c.unchecked_transaction()?;
            tx.execute(change, [id])?;
            assert!(
                photo(&tx, "query")?["regions"][0]["suggested_name"].is_null(),
                "{change}"
            );
        }
        mutate(&c, &json!({"op":"label", "region_id":id, "name":"Fern"}))?;
        assert!(photo(&c, "query")?["regions"][0]["suggested_name"].is_null());
        mutate(&c, &json!({"op":"unlabel", "region_id":id}))?;
        assert_eq!(photo(&c, "drawn")?["regions"], json!([]));
        Ok(())
    }

    #[test]
    fn subject_detail_counts_each_full_photo_once_without_enriching_crops() -> TestResult {
        let c = db()?;
        for id in ["mixed", "other", "excluded", "suggested", "empty"] {
            insert_photo(&c, id, true)?;
        }
        c.execute_batch(
            "INSERT INTO regions(id,photo_id,kind,x,y,w,h,embedding,suggested_name) VALUES
                ('a','mixed','person',0,0,.2,.3,x'01',NULL),
                ('b','mixed','person',.4,0,.2,.3,x'01',NULL),
                ('cat','mixed','cat',0,.4,.2,.3,NULL,NULL),
                ('c','other','person',0,0,.2,.3,x'01',NULL),
                ('d','excluded','person',0,0,.2,.3,x'01',NULL),
                ('q','suggested','person',0,0,.2,.3,x'01','Rosa'),
                ('e','empty','person',0,0,.2,.3,NULL,NULL);
             INSERT INTO labels VALUES ('a','Rosa'),('b','Rosa'),('c','Rosa'),('d','Rosa'),('cat','Mittens');
             UPDATE photos SET captured_at='2025-01-01',date_override='2025-01-03' WHERE id='mixed';
             UPDATE photos SET captured_at='2025-01-03' WHERE id='other';
             UPDATE photos SET excluded=1,captured_at='2025-01-02' WHERE id='excluded';
             INSERT INTO themes VALUES (101,'Lights',''),(102,'Veto',''),(103,'Weak','');
             INSERT INTO theme_scores VALUES ('mixed',101,.99),('mixed',102,.98),('mixed',103,.64),
                 ('other',101,.66),('excluded',102,.99),('suggested',101,.99);
             INSERT INTO photo_themes VALUES ('mixed','VETO',0),('mixed','Retired',1),('excluded','Retired',1);",
        )?;
        let detail = subjects::detail(&c, "a")?;
        let members = detail["members"].as_array().ok_or("Missing members")?;
        assert_eq!(members.len(), 4);
        for (member, (id, photo, date, excluded, counts)) in members.iter().zip([
            ("a", "mixed", "2025-01-03", false, [2, 1, 2]),
            ("b", "mixed", "2025-01-03", false, [2, 1, 2]),
            ("c", "other", "2025-01-03", false, [1, 0, 1]),
            ("d", "excluded", "2025-01-02", true, [1, 0, 2]),
        ]) {
            assert_eq!(member["id"], id);
            assert_eq!(member["photo_id"], photo);
            assert_eq!(member["captured_at"], date);
            assert_eq!(member["excluded"], excluded);
            for (field, count) in ["people", "cats", "themes"].into_iter().zip(counts) {
                assert_eq!(member[field], count, "{id}/{field}");
            }
        }
        let empty = subjects::detail(&c, "e")?;
        let list = subjects::list(&c)?;
        assert_eq!(detail["suggestions"][0]["id"], "q");
        assert_eq!(list[0]["key"], detail["key"]);
        for field in ["people", "cats", "themes"] {
            assert_eq!(empty["members"][0][field], 0);
            assert!(detail["suggestions"][0].get(field).is_none());
            assert!(list[0]["cover"].get(field).is_none());
        }
        Ok(())
    }

    #[test]
    fn subject_review_preserves_confirmations_splits_and_calendar_rules() -> TestResult {
        let c = db()?;
        for id in ["a", "b", "c", "d", "e", "f", "g", "h"] {
            insert_photo(&c, id, true)?;
        }
        c.execute_batch("INSERT INTO regions(id,photo_id,kind,x,y,w,h,embedding,cluster_id)
            SELECT id,id,'person',0,0,.2,.3,x'01',CASE WHEN id IN ('a','b','c') THEN 'auto:1' END FROM photos;
            INSERT INTO labels VALUES('d','Rosa'),('h','Rosa');
            INSERT INTO subject_preferences VALUES('person','ROSA','favorite');
            UPDATE regions SET suggested_name='Rosa' WHERE id IN ('e','f','g');
            INSERT INTO rules(title,kind,start,frame_ids,names,themes,priority)
                VALUES('Birthday','annual','06-24','[]','[\"Rosa\",\"Rose\"]','[]',1);")?;
        let groups = subjects::list(&c)?;
        assert_eq!(groups[0]["photos"], 2);
        assert_eq!(groups[0]["suggestions"], 3);
        assert_eq!(groups[0]["preference"], "favorite");
        assert_eq!(groups[1]["photos"], 3);
        assert_eq!(groups[1]["preference"], "normal");
        let choices = subjects::unnamed(&c)?;
        assert_eq!(choices.as_array().map(Vec::len), Some(1));
        assert_eq!(choices[0]["key"], groups[1]["key"]);
        let mut detail = subjects::detail(&c, "a")?;
        let members = detail["members"].as_array_mut().ok_or("Missing members")?;
        for member in members {
            let member = member.as_object_mut().ok_or("Missing member")?;
            for field in ["people", "cats", "themes"] {
                member.remove(field);
            }
        }
        assert_eq!(choices[0]["members"], detail["members"]);
        assert_eq!(library(&c, 0)?["names"], json!(["Rosa"]));
        let unnamed = &groups[1]["key"];
        let rosa = &groups[0]["key"];
        let review = json!({"op":"confirm","key":rosa,"ids":["e","f"]});
        // A decision on a second tab must block stale bulk and individual confirmations.
        let edit = c.unchecked_transaction()?;
        edit.execute(
            "INSERT INTO subject_separations VALUES('e','split',0),('a','split',1)",
            [],
        )?;
        save_label(&edit, "a", "Rosa")?;
        assert!(subjects::edit(&edit, &review).is_err());
        assert!(
            mutate(
                &edit,
                &json!({"op":"confirm","region_id":"e","name":"Rosa"})
            )
            .is_err()
        );
        edit.rollback()?;
        subjects::edit(&c, &review)?;
        assert!(subjects::edit(&c, &review).is_err());
        subjects::edit(&c, &json!({"op":"reject","key":rosa,"ids":["g"]}))?;
        subjects::edit(
            &c,
            &json!({"op":"name","key":unnamed,"ids":["a","b","c"],"name":"Rose"}),
        )?;
        let rose = &subjects::detail(&c, "a")?["key"];
        c.execute(
            "INSERT INTO subject_preferences VALUES ('person','Rose','more_often')",
            [],
        )?;
        subjects::edit(
            &c,
            &json!({"op":"merge","key":rose,"ids":["a","b","c"],
            "target":rosa,"target_ids":["d","e","f","h"]}),
        )?;
        let mut split = json!({"op":"split","key":rosa,"ids":["b","d"],
                               "member_ids":["a","b","c","d","e","f"]});
        assert!(subjects::edit(&c, &split).is_err(), "h was not reviewed");
        split["member_ids"] = json!(["a", "b", "c", "d", "e", "f", "h"]);
        subjects::edit(&c, &split)?;
        let split = subjects::detail(&c, "b")?;
        assert_eq!(split["members"].as_array().map(Vec::len), Some(2));
        assert_eq!(split["key"], subjects::detail(&c, "d")?["key"]);
        let groups = subjects::list(&c)?;
        assert_eq!(groups[0]["preference"], "favorite");
        assert!(
            groups
                .as_array()
                .ok_or("expected groups")?
                .iter()
                .any(|g| g["key"] == split["key"] && g["preference"] == "normal")
        );
        subjects::edit(
            &c,
            &json!({"op":"name","key":rosa,"ids":["a","c","e","f","h"],"name":"Rosie"}),
        )?;
        let library = library(&c, 0)?;
        assert_eq!(library["names"], json!(["Rosie"]));
        assert_eq!(library["rules"][0]["names"], json!(["Rosie"]));
        assert_eq!(subjects::list(&c)?[0]["preference"], "favorite");
        assert_eq!(
            c.query_row("SELECT name FROM subject_preferences", [], |r| r
                .get::<_, String>(0))?,
            "Rosie"
        );
        assert_eq!(
            c.query_row("SELECT count(*) FROM subject_preferences", [], |r| r
                .get::<_, i64>(0))?,
            1
        );
        assert_eq!(library["examples"][0]["count"], 5);
        assert_eq!(
            c.query_row(
                "SELECT count(*) FROM rejections WHERE name='Rosie'",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            3
        );
        Ok(())
    }

    #[test]
    fn reusing_a_name_after_removing_its_last_label_starts_at_normal() -> TestResult {
        let c = db()?;
        for id in ["a", "b", "cat"] {
            insert_photo(&c, id, true)?;
        }
        c.execute_batch(
            "INSERT INTO regions(id,photo_id,kind,x,y,w,h)
             SELECT id,id,CASE WHEN id='cat' THEN 'cat' ELSE 'person' END,0,0,.2,.3 FROM photos;
             INSERT INTO labels VALUES ('a','Rosa'),('b','ROSA'),('cat','Rosa');
             INSERT INTO subject_preferences VALUES ('person','rosa','favorite'),('cat','ROSA','more_often');",
        )?;
        let preference = |key: &str| -> Result<Value, String> {
            Ok(subjects::list(&c)?
                .as_array()
                .and_then(|groups| groups.iter().find(|g| g["key"] == key))
                .ok_or("Missing subject")?["preference"]
                .clone())
        };
        assert_eq!(preference("person:name:rosa")?, "favorite");
        mutate(&c, &json!({"op":"unlabel","region_id":"a"}))?;
        assert_eq!(preference("person:name:rosa")?, "favorite");
        mutate(&c, &json!({"op":"label","region_id":"b","name":"Rose"}))?;
        mutate(&c, &json!({"op":"label","region_id":"a","name":"Rosa"}))?;
        assert_eq!(preference("person:name:rosa")?, "normal");
        assert_eq!(preference("cat:name:rosa")?, "more_often");

        mutate(&c, &json!({"op":"unlabel","region_id":"cat"}))?;
        mutate(&c, &json!({"op":"label","region_id":"cat","name":"Rosa"}))?;
        assert_eq!(preference("cat:name:rosa")?, "normal");
        Ok(())
    }

    #[test]
    fn naming_a_cat_checks_the_box_shown_for_review() -> TestResult {
        let c = db()?;
        insert_photo(&c, "photo", true)?;
        c.execute(
            "INSERT INTO regions(id,photo_id,kind,x,y,w,h,model) VALUES('cat','photo','cat',.1,.2,.8,.6,'pet')",
            [],
        )?;
        let assign = |groups: &Value| {
            subjects::edit(
                &c,
                &json!({"op":"assign", "groups":groups, "name":"Mittens"}),
            )
        };
        let before = subjects::unnamed(&c)?;
        c.execute("UPDATE regions SET cat_head='[0.6,0.3,0.2,0.25]'", [])?;
        assert!(assign(&before).is_err(), "the body crop is stale");

        let photo = photo(&c, "photo")?;
        let region = &photo["regions"][0];
        assert!(region.get("head").is_none());
        let gallery = subjects::list(&c)?;
        let detail = subjects::detail(&c, "cat")?;
        let choices = subjects::unnamed(&c)?;
        for shown in [
            region,
            &gallery[0]["cover"],
            &detail["members"][0],
            &choices[0]["members"][0],
        ] {
            assert_eq!(shown["id"], "cat");
            assert_eq!(
                ["x", "y", "w", "h"].map(|k| shown[k].as_f64()),
                [0.6, 0.3, 0.2, 0.25].map(Some)
            );
        }
        assign(&choices)?;
        Ok(())
    }

    #[test]
    fn subject_selection_keeps_the_gallery_order_and_all_appearances() -> TestResult {
        let c = db()?;
        for id in ["a", "b", "c"] {
            insert_photo(&c, id, true)?;
        }
        c.execute_batch(
            "INSERT INTO regions(id,photo_id,kind,x,y,w,h,embedding,cluster_id) VALUES
             ('a','a','person',0,0,.2,.3,x'01','auto:1'),
             ('b','a','person',0,0,.3,.3,x'01','auto:1'),
             ('c','b','person',0,0,.8,.8,x'01',NULL),
             ('d','c','cat',0,0,.4,.4,NULL,NULL);",
        )?;
        let gallery = subjects::list(&c)?;
        let choices = subjects::unnamed(&c)?;
        // A group can contain more than one detection in a single photo.
        assert_eq!(gallery[0]["photos"], 1);
        assert_eq!(gallery[0]["count"], 2);
        assert_eq!(choices[0]["members"][1]["id"], "a");
        for (i, id) in ["b", "c", "d"].iter().enumerate() {
            assert_eq!(gallery[i]["cover"]["id"], *id);
            assert_eq!(choices[i]["key"], gallery[i]["key"]);
            assert_eq!(choices[i]["members"][0], gallery[i]["cover"]);
        }
        Ok(())
    }

    #[test]
    fn subject_recommendations_require_current_membership_and_respect_separation() -> TestResult {
        let c = db()?;
        for id in ["a", "b", "c"] {
            insert_photo(&c, id, true)?;
        }
        c.execute_batch(
            "INSERT INTO regions(id,photo_id,kind,x,y,w,h,embedding,cluster_id)
             VALUES ('a','a','person',0,0,.2,.3,x'01','auto:1'),
                    ('b','b','person',0,0,.4,.5,x'01','auto:1'),
                    ('c','c','person',0,0,.2,.3,x'01',NULL);
             INSERT INTO subject_matches VALUES ('a',7,2),('b',7,2),('c',7,1);",
        )?;
        let mut merge = json!({"op":"merge","key":"person:auto:1","ids":["a","b"],
            "target":"person:single:c","target_ids":["c"],"recommended":true});
        let mut groups = subjects::list(&c)?;
        assert_eq!(groups[0]["cover"]["id"], "b");
        assert_eq!(groups[0]["match"], 7);
        assert_eq!(groups[1]["match"], 7);

        let photo_edit = c.unchecked_transaction()?;
        let label = json!({"op":"label","region_id":"a","name":"Ana"});
        mutate(&photo_edit, &label)?;
        let after_label = subjects::list(&photo_edit)?;
        assert_eq!(after_label[1]["cover"]["id"], "b");
        assert!(after_label[1]["match"].is_null());
        let mut smaller_merge = merge.clone();
        smaller_merge["ids"] = json!(["b"]);
        assert!(subjects::edit(&photo_edit, &smaller_merge).is_err());
        photo_edit.rollback()?;

        // A new top match for one side must not veto an unchanged pair under review.
        let reranked = c.unchecked_transaction()?;
        reranked.execute("UPDATE subject_matches SET pair=8 WHERE region_id='c'", [])?;
        subjects::edit(&reranked, &merge)?;
        reranked.rollback()?;

        let mut separate = merge.clone();
        separate["op"] = json!("separate");
        subjects::edit(&c, &separate)?;
        groups[0]["match"] = Value::Null;
        groups[1]["match"] = Value::Null;
        assert_eq!(subjects::list(&c)?, groups);
        assert!(subjects::edit(&c, &merge).is_err());
        merge["recommended"] = json!(false);
        subjects::edit(&c, &merge)?;
        let merged = subjects::detail(&c, "a")?;
        assert_eq!(merged["members"].as_array().map(Vec::len), Some(3));
        Ok(())
    }

    #[test]
    fn subject_review_returns_complete_valid_pairs_in_worker_order() -> TestResult {
        let c = db()?;
        for id in ["a", "a2", "b", "c", "d", "e"] {
            insert_photo(&c, id, true)?;
        }
        c.execute_batch(
            "INSERT INTO regions(id,photo_id,kind,x,y,w,h,embedding,cluster_id)
             SELECT id,id,CASE WHEN id IN ('c','d') THEN 'cat' ELSE 'person' END,
                    0,0,.2,.3,x'01',CASE WHEN id IN ('a','a2') THEN 'auto:a' END FROM photos;
             UPDATE photos SET captured_at='2026-07-14T19:31:00' WHERE id='a2';
             UPDATE regions SET w=.6,h=.7,cat_head='[0,0,0.2,0.3]' WHERE id='c';
             INSERT INTO subject_matches VALUES ('a',9,2),('a2',9,2),('b',9,1),('c',2,1),('d',2,1);",
        )?;
        let people = subjects::detail(&c, "a")?;
        assert_eq!(people["members"][0]["id"], "a2");
        assert_eq!(people["members"][0]["captured_at"], "2026-07-14T19:31:00");
        let crop = |id, captured_at: Option<&str>| {
            json!({"id":id,"photo_id":id,"x":0.0,"y":0.0,"w":0.2,"h":0.3,
                   "recognizable":true,"excluded":false,"body_only":false,"captured_at":captured_at})
        };
        let cats = json!([
            {"key":"cat:single:c", "kind":"cat", "members":[crop("c", None)]},
            {"key":"cat:single:d", "kind":"cat", "members":[crop("d", None)]}
        ]);
        assert_eq!(
            subjects::recommendations(&c)?,
            json!([cats, [
                {"key":"person:auto:a", "kind":"person", "members":[crop("a2", Some("2026-07-14T19:31:00")), crop("a", None)]},
                {"key":"person:single:b", "kind":"person", "members":[crop("b", None)]}
            ]])
        );
        for change in [
            "UPDATE photos SET excluded=1 WHERE id='b'",
            "UPDATE photos SET available=0 WHERE id='a2'",
            "UPDATE regions SET embedding=NULL WHERE id='b'",
            "INSERT INTO labels VALUES('a2','Ana')",
            "UPDATE regions SET kind='cat' WHERE id='b'",
            "UPDATE regions SET photo_id='a2' WHERE id='b'",
            "UPDATE subject_matches SET group_size=1 WHERE region_id='a'",
            "DELETE FROM subject_matches WHERE region_id='a2'",
            "INSERT INTO subject_matches VALUES('e',9,1)",
            "INSERT INTO subject_separations VALUES('a2','apart',0),('b','apart',1)",
        ] {
            let tx = c.unchecked_transaction()?;
            tx.execute(change, [])?;
            assert_eq!(subjects::recommendations(&tx)?, json!([cats]), "{change}");
        }
        Ok(())
    }

    #[test]
    fn likely_matches_rank_groups_and_names_beyond_the_cached_review_pair() -> TestResult {
        let c = db()?;
        insert_faces(
            &c,
            &[("a", -20.), ("b", 20.), ("rose1", 50.), ("rose2", -55.)],
        )?;
        insert_faces(&c, &[("c", -45.), ("z", 45.), ("d", 54.), ("far", 70.)])?;
        c.execute_batch(
            "UPDATE regions SET cluster_id='auto:ab' WHERE id IN ('a','b');
             INSERT INTO labels VALUES('rose1','Rose'),('rose2','ROSE');
             INSERT INTO subject_matches VALUES('a',1,2),('b',1,2),('z',1,1);",
        )?;
        // Neither face alone matches both confirmations. Together they have
        // independent support (~0.64 and ~0.57), enough for the manual picker.
        let detail = subjects::detail(&c, "a")?;
        assert_eq!(
            detail["likely_matches"],
            json!(["person:single:c", "person:single:z", "person:name:rose"])
        );
        assert_eq!(detail["suggestions"], json!([]));
        assert_eq!(subjects::detail(&c, "rose1")?["likely_matches"], json!([]));

        // A stale pair must not hide a new group or retain the former singleton.
        c.execute(
            "UPDATE regions SET cluster_id='manual:merge:cz' WHERE id IN ('c','z')",
            [],
        )?;
        assert_eq!(
            subjects::detail(&c, "b")?["likely_matches"],
            json!([
                "person:manual:merge:cz",
                "person:name:rose",
                "person:single:d"
            ])
        );
        // A conflict or missing evidence on just one member rules out the group.
        for change in [
            "UPDATE regions SET photo_id='b' WHERE id='z'",
            "INSERT INTO subject_separations VALUES('b','apart',0),('z','apart',1)",
            "UPDATE photos SET excluded=1 WHERE id='z'",
            "UPDATE regions SET model='other' WHERE id='z'",
            "UPDATE regions SET cluster_id='manual:old' WHERE id IN ('c','z')",
            "UPDATE regions SET kind='cat' WHERE id IN ('c','z')",
        ] {
            let tx = c.unchecked_transaction()?;
            tx.execute(change, [])?;
            let detail = subjects::detail(&tx, "a")?;
            assert_eq!(
                detail["likely_matches"],
                json!(["person:name:rose", "person:single:d"]),
                "{change}"
            );
        }
        Ok(())
    }

    #[test]
    fn likely_matches_require_independent_unambiguous_confirmations() -> TestResult {
        let c = db()?;
        insert_faces(
            &c,
            &[("q", 0.), ("a", 30.), ("b", 35.), ("w", 80.), ("p", 0.)],
        )?;
        c.execute_batch(
            "INSERT INTO labels VALUES('a','Ana'),('b','ANA'),('w','Ana');
             UPDATE regions SET manual_model=model,model='manual' WHERE id='b';
             UPDATE regions SET suggested_name='ana' WHERE id='p';",
        )?;
        assert_eq!(
            subjects::detail(&c, "q")?["likely_matches"],
            json!(["person:name:ana"])
        );
        // A pending suggestion cannot stand in for a missing second confirmation.
        for change in [
            "UPDATE regions SET photo_id='a' WHERE id='b'",
            "UPDATE photos SET excluded=1 WHERE id='b'",
            "UPDATE photos SET available=0 WHERE id='b'",
            "UPDATE regions SET manual_model='other' WHERE id='b'",
            "UPDATE regions SET manual_model=NULL WHERE id='b'",
            "DELETE FROM labels WHERE region_id='b'",
            "UPDATE regions SET embedding=NULL WHERE id='q'",
            "UPDATE regions SET embedding=NULL WHERE id='b'",
            "UPDATE regions SET embedding=x'01' WHERE id='b'",
            "UPDATE regions SET embedding=zeroblob(512) WHERE id='b'",
            "INSERT INTO rejections VALUES('q','ANA')",
            "UPDATE regions SET photo_id='q',model='manual',embedding=NULL WHERE id='w'",
            "INSERT INTO subject_separations VALUES('q','split',0),('w','split',1)",
        ] {
            let tx = c.unchecked_transaction()?;
            tx.execute(change, [])?;
            let detail = subjects::detail(&tx, "q")?;
            assert_eq!(detail["likely_matches"], json!([]), "{change}");
        }
        // A single close confirmation for a competing name is enough to veto Ana.
        insert_faces(&c, &[("rival", 40.)])?;
        save_label(&c, "rival", "Anna")?;
        assert_eq!(subjects::detail(&c, "q")?["likely_matches"], json!([]));
        Ok(())
    }

    #[test]
    fn photo_overrides_supersede_scores_and_survive_theme_renames() -> TestResult {
        let c = db()?;
        insert_photo(&c, "party", true)?;
        mutate(
            &c,
            &json!({"op":"theme_save", "name":"São João", "description":"Street party"}),
        )?;
        mutate(
            &c,
            &json!({"op":"theme_save", "name":"Winter", "description":"Snow"}),
        )?;
        let id: i64 = c.query_row(
            "SELECT id FROM themes WHERE name = 'São João'",
            [],
            |row| row.get(0),
        )?;
        c.execute(
            "INSERT INTO theme_scores (photo_id, theme_id, score)
             SELECT 'party', id, CASE WHEN name = 'São João' THEN 1.0 ELSE 0.0 END FROM themes",
            [],
        )?;
        mutate(
            &c,
            &json!({"op":"theme_save", "id":id, "name":"São João outdoors", "description":"Street party"}),
        )?;
        let before = library(&c, 0)?;
        assert_eq!(
            before["photos"][0]["themes"],
            json!([
                {"name":"São João outdoors", "enabled":true, "manual":false}
            ])
        );
        mutate(
            &c,
            &json!({"op":"photo_theme", "photo_id":"party", "name":"São João outdoors", "enabled":false}),
        )?;
        let overridden = library(&c, 0)?;
        assert_ne!(overridden["library_revision"], before["library_revision"]);
        assert_eq!(
            overridden["photos"][0]["themes"],
            json!([
                {"name":"São João outdoors", "enabled":false, "manual":true}
            ])
        );
        mutate(
            &c,
            &json!({"op":"photo_theme", "photo_id":"party", "name":"Family", "enabled":true}),
        )?;
        mutate(
            &c,
            &json!({"op":"rule_save", "title":"Party", "kind":"annual", "start":"06-23",
            "end":"06-24", "frame_ids":[], "names":[], "themes":["São João outdoors"]}),
        )?;
        mutate(
            &c,
            &json!({"op":"theme_save", "id":id, "name":"São João at home", "description":"Our São João party"}),
        )?;
        let after = library(&c, 0)?;
        assert!(
            after["themes"]
                .as_array()
                .ok_or("expected themes")?
                .iter()
                .any(|theme| theme["name"] == "São João at home" && theme["id"] == id)
        );
        assert_eq!(after["rules"][0]["themes"], json!(["São João at home"]));
        assert_eq!(
            after["photos"][0]["themes"],
            json!([
                {"name":"Family", "enabled":true, "manual":true},
                {"name":"São João at home", "enabled":false, "manual":true}
            ])
        );
        Ok(())
    }

    #[test]
    fn resets_manual_theme_decisions_on_excluded_photos() -> TestResult {
        let c = db()?;
        insert_photo(&c, "party", true)?;
        c.execute_batch(
            "UPDATE photos SET excluded=1 WHERE id='party';
             INSERT INTO theme_scores SELECT 'party',id,.99 FROM themes WHERE name='Easter';
             INSERT INTO photo_themes VALUES ('party','easter',0),('party','Christmas',1);",
        )?;
        let reset = |name, previous| json!({"op":"photo_theme", "photo_id":"party", "name":name, "enabled":null, "previous":previous});
        let before = library(&c, 0)?;
        assert_eq!(
            before["photos"][0]["themes"],
            json!([
                {"name":"Christmas", "enabled":true, "manual":true},
                {"name":"Easter", "enabled":false, "manual":true}
            ])
        );
        let invalid = json!({"op":"photo_theme", "photo_id":"party", "name":"Easter"});
        let missing_previous =
            json!({"op":"photo_theme", "photo_id":"party", "name":"Easter", "enabled":null});
        for command in [
            invalid,
            missing_previous,
            reset("Easter", true),
            reset("Halloween", false),
        ] {
            assert!(mutate(&c, &command).is_err());
            assert_eq!(library(&c, 0)?, before);
        }
        mutate(&c, &reset("Easter", false))?;
        mutate(&c, &reset("Christmas", true))?;
        let after = library(&c, 0)?;
        assert_ne!(after["library_revision"], before["library_revision"]);
        assert_eq!(after["photos"][0]["excluded"], true);
        assert_eq!(
            after["photos"][0]["themes"],
            json!([{"name":"Easter", "enabled":true, "manual":false}])
        );
        assert!(mutate(&c, &reset("Easter", false)).is_err());
        assert_eq!(library(&c, 0)?, after);

        c.execute_batch(
            "INSERT INTO photo_themes VALUES ('party','Easter',1);
             UPDATE photos SET available=0 WHERE id='party';",
        )?;
        assert_eq!(
            mutate(&c, &reset("Easter", true)),
            Err(PHOTO_NOT_FOUND.into())
        );
        c.execute("UPDATE photos SET available=1 WHERE id='party'", [])?;
        assert_eq!(photo(&c, "party")?["themes"][0]["manual"], true);
        Ok(())
    }

    #[test]
    fn paginates_available_photos_including_excluded_and_lists_off_page_names() -> TestResult {
        let c = db()?;
        for index in 0..50 {
            insert_photo(&c, &format!("photo-{index:02}"), index != 49)?;
        }
        c.execute(
            "UPDATE photos SET filename='at-the-beach.jpg' WHERE id='photo-00'",
            [],
        )?;
        mutate(
            &c,
            &json!({"op":"exclude", "photo_id":"photo-00", "excluded":true}),
        )?;
        mutate(
            &c,
            &json!({"op":"region_add", "photo_id":"photo-48", "kind":"person", "name":"Alice",
            "x":0, "y":0, "w":1, "h":1}),
        )?;
        let first = library(&c, 0)?;
        let photos = first["photos"].as_array().ok_or("expected photos")?;
        assert_eq!(first["photo_total"], 49);
        assert_eq!(photos.len(), 48);
        assert_eq!(photos[0]["id"], "photo-00");
        assert_eq!(photos[0]["filename"], "at-the-beach.jpg");
        assert_eq!(photos[0]["excluded"], true);
        assert_eq!(first["names"], json!(["Alice"]));
        let next = library(&c, 48)?;
        assert_eq!(next["photos"].as_array().ok_or("expected photos")?.len(), 1);
        assert_eq!(next["photos"][0]["id"], "photo-48");
        assert_eq!(photo(&c, "photo-48")?, next["photos"][0]);
        Ok(())
    }

    #[test]
    fn keeps_photo_date_groups_in_gallery_order_across_pages() -> TestResult {
        let c = db()?;
        for index in 0..51 {
            insert_photo(&c, &format!("photo-{index:02}"), index != 50)?;
        }
        c.execute_batch(
            "UPDATE photos SET captured_at='2026-07-13T23:59:00-03:00' WHERE id < 'photo-49';
             UPDATE photos SET captured_at='2026-07-14T00:01:00+03:00' WHERE id='photo-00';
             UPDATE photos SET captured_at='2026-07-15T00:00:00' WHERE id='photo-50';",
        )?;
        let days = json!([
            {"date":"2026-07-14", "count":1},
            {"date":"2026-07-13", "count":48},
            {"date":null, "count":1},
        ]);
        assert_eq!(library(&c, 0)?["photo_days"], days);
        let next = photos(&c, 48, Some(50), Some(0))?;
        assert_eq!(next["photos"][0]["id"], "photo-48");
        assert_eq!(next["photos"][1]["id"], "photo-49");
        assert!(next.get("photo_days").is_none());
        assert_eq!(photos(&c, 48, Some(49), None)?["photo_days"], days);
        let correction = json!({"op":"photo_date","photo_id":"photo-49","previous":null,
            "previous_source":null,"date":"2024-02-29"});
        mutate(&c, &correction)?;
        let revised = photos(&c, 48, Some(50), Some(0))?;
        assert_eq!(revised["photo_days"][2]["date"], "2024-02-29");
        assert_eq!(revised["photos"][1]["date_source"], "manual");
        assert_eq!(mutate(&c, &correction), Err(DATE_CHANGED.into()));
        Ok(())
    }

    #[test]
    fn correcting_an_estimate_keeps_the_imported_timestamp_for_reset() -> TestResult {
        let c = db()?;
        insert_photo(&c, "a", true)?;
        c.execute(
            "UPDATE photos SET captured_at='2024-01-02T03:04:05', date_source='filename'",
            [],
        )?;
        let original = photo(&c, "a")?;
        let mut edit = json!({"op":"photo_date","photo_id":"a","date":"2025-02-29",
            "previous":original["captured_at"],"previous_source":"filename"});
        assert!(mutate(&c, &edit).is_err());
        edit["date"] = json!("2001-02-03");
        mutate(&c, &edit)?;
        assert_eq!(photo(&c, "a")?["captured_at"], "2001-02-03");
        mutate(
            &c,
            &json!({"op":"photo_date","photo_id":"a","date":null,
            "previous":"2001-02-03","previous_source":"manual"}),
        )?;
        assert_eq!(photo(&c, "a")?, original);
        Ok(())
    }

    fn db() -> rusqlite::Result<Connection> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(SCHEMA)?;
        Ok(c)
    }

    fn insert_faces(c: &Connection, faces: &[(&str, f32)]) -> rusqlite::Result<()> {
        for &(id, degrees) in faces {
            insert_photo(c, id, true)?;
            let mut face = [0_f32; 128];
            (face[1], face[0]) = degrees.to_radians().sin_cos();
            let bytes: Vec<_> = face.into_iter().flat_map(f32::to_le_bytes).collect();
            c.execute(
                "INSERT INTO regions(id,photo_id,kind,x,y,w,h,model,embedding)
                 VALUES(?1,?1,'person',0,0,.2,.3,'yunet23-sface21:v1',?2)",
                params![id, bytes],
            )?;
        }
        Ok(())
    }

    fn insert_photo(c: &Connection, id: &str, available: bool) -> rusqlite::Result<usize> {
        c.execute(
            "INSERT INTO photos (id, source, thumb, width, height, available)
             VALUES (?1, '/data/sources/' || ?1, '/data/thumbs/' || ?1, 960, 720, ?2)",
            params![id, available],
        )
    }
}
