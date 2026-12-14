//! Calendar eligibility comes first; novelty is only compared inside the eligible set.
use std::collections::BTreeMap;

use jiff::{
    Timestamp, ToSpan,
    civil::{Date, Time, date},
    tz::{AmbiguousOffset, TimeZone},
};
use rusqlite::{Connection, Row, params};

use crate::calendar::{RuleDates, parse_cadence, parse_times, parse_timezone};
use crate::engine::StoreResult as Result;

// Minimum image/text cosine for automatic theme eligibility, not a probability.
pub(crate) const THEME_FLOOR: f64 = 0.65;
const RECENT_OFFERS: i64 = 12;
const NEAR_DUPLICATE: f64 = 0.92;

/// Coordinate previews and wakes using one calendar per transaction. A cache hit on the
/// dashboard needs the time zone, but doesn't need to decode the rules or read the library.
pub(crate) struct Planner<'db> {
    db: &'db Connection,
    zone: TimeZone,
    cadence: i64,
    times: String,
    calendar: Option<Calendar>,
}

impl<'db> Planner<'db> {
    pub(crate) fn new(db: &'db Connection) -> Result<Self> {
        let (zone, cadence, times): (String, _, _) = db.query_row(
            "SELECT timezone,cadence,times FROM config WHERE id=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        Ok(Self {
            db,
            zone: parse_timezone(&zone)?,
            cadence,
            times,
            calendar: None,
        })
    }

    pub(crate) fn ensure_plans(&mut self, now: Timestamp) -> Result<()> {
        let db = self.db;
        let batch = PlanBatch::load(db, &self.zone, now)?;
        if batch.pending.is_empty() {
            return Ok(());
        }
        batch.save(db, self.calendar()?)
    }

    pub(crate) fn next(&mut self, frame: &str, after: Timestamp) -> Result<Timestamp> {
        self.calendar()?.next(frame, after)
    }

    fn calendar(&mut self) -> Result<&Calendar> {
        Ok(match &mut self.calendar {
            Some(calendar) => calendar,
            empty => empty.insert(Calendar::load(
                self.db,
                self.zone.clone(),
                self.cadence,
                &self.times,
            )?),
        })
    }
}

#[derive(Default)]
struct PlanBatch {
    pending: Vec<PendingPlan>,
    planned: BTreeMap<String, f64>,
}

struct PendingPlan {
    frame: String,
    wake: String,
    at: Timestamp,
    day: Date,
}

impl PlanBatch {
    fn load(db: &Connection, zone: &TimeZone, now: Timestamp) -> Result<Self> {
        let mut query = db.prepare(
            "SELECT f.id,f.next_wake,p.local_day,p.photo_id FROM frames f
             LEFT JOIN plans p ON p.frame_id=f.id AND p.slot=f.next_wake",
        )?;
        let mut rows = query.query([])?;
        let mut batch = Self::default();
        while let Some(row) = rows.next()? {
            let wake: String = row.get(1)?;
            let at = crate::timestamps::parse(&wake)?.max(now);
            let day = zone.to_datetime(at).date();
            // A late frame can cross a calendar boundary even when its wake hasn't changed.
            let saved_day: Option<String> = row.get(2)?;
            if saved_day.as_deref() == Some(&day.to_string()) {
                if let Some(photo) = row.get::<_, Option<String>>(3)? {
                    batch.planned.insert(photo, 0.9);
                }
            } else {
                batch.pending.push(PendingPlan {
                    frame: row.get(0)?,
                    wake,
                    at,
                    day,
                });
            }
        }
        Ok(batch)
    }

    fn save(mut self, db: &Connection, calendar: &Calendar) -> Result<()> {
        let photos = load_photos(db)?;
        let history = load_history(db)?;
        let mut save = db.prepare(
            "INSERT OR REPLACE INTO plans(frame_id,slot,local_day,photo_id,reason) VALUES(?,?,?,?,?)",
        )?;
        // Pick in wake-time order, breaking simultaneous wakes by stable frame ID.
        self.pending
            .sort_unstable_by(|a, b| a.at.cmp(&b.at).then_with(|| a.frame.cmp(&b.frame)));
        for PendingPlan {
            frame, wake, day, ..
        } in self.pending
        {
            let active = calendar.active(&frame, day);
            let references = References::new(&frame, &history, &self.planned, &photos);
            let pick = choose(&photos, &references, active);
            save.execute(params![
                frame,
                wake,
                day.to_string(),
                pick.photo_id,
                pick.reason
            ])?;
            if let Some(photo) = pick.photo_id {
                self.planned.insert(photo, 1.0);
            }
        }
        Ok(())
    }
}

pub(crate) struct Pick {
    pub(crate) photo_id: Option<String>,
    pub(crate) reason: String,
}

struct Calendar {
    zone: TimeZone,
    cadence: i64,
    times: Vec<Time>,
    rules: Vec<Rule>,
}

struct Rule {
    title: String,
    dates: RuleDates,
    frames: Vec<String>,
    names: Vec<String>,
    themes: Vec<String>,
    cadence: Option<i64>,
    times: Option<Vec<Time>>,
}

impl Calendar {
    fn load(db: &Connection, zone: TimeZone, cadence: i64, times: &str) -> Result<Self> {
        let mut statement = db.prepare(
            "SELECT title,kind,start,end,frame_ids,names,themes,cadence,times
             FROM rules ORDER BY priority DESC,id",
        )?;
        let mut rows = statement.query([])?;
        let mut rules = Vec::new();
        while let Some(row) = rows.next()? {
            let title: String = row.get(0)?;
            let kind: String = row.get(1)?;
            let start: Option<String> = row.get(2)?;
            let end: Option<String> = row.get(3)?;
            let dates = RuleDates::parse(&kind, start.as_deref(), end.as_deref())
                .map_err(|why| format!("Rule '{title}': {why}"))?;
            let days: Option<i64> = row.get(7)?;
            let hours: Option<String> = row.get(8)?;
            rules.push(Rule {
                title,
                dates,
                frames: string_list(row, 4)?,
                names: string_list(row, 5)?,
                themes: string_list(row, 6)?,
                cadence: days.map(|days| parse_cadence(Some(days))).transpose()?,
                times: hours.as_deref().map(decode_times).transpose()?,
            });
        }
        Ok(Self {
            zone,
            cadence: parse_cadence(Some(cadence))?,
            times: decode_times(times)?,
            rules,
        })
    }

    fn next(&self, frame: &str, after: Timestamp) -> Result<Timestamp> {
        // Household cadence counts civil days: January 1, 1 CE is day one.
        const CADENCE_ORIGIN: Date = date(0, 12, 31);
        let today = self.zone.to_datetime(after).date();
        for offset in 0..=730 {
            let Ok(day) = today.checked_add(offset.days()) else {
                break;
            };
            let active = self.active(frame, day);
            let (cadence, origin) = active
                .map_or((self.cadence, CADENCE_ORIGIN), |(rule, start)| {
                    (rule.cadence.unwrap_or(self.cadence), start)
                });
            let day_index = i64::from((day - origin).get_days());
            if day_index.rem_euclid(cadence) != 0 {
                continue;
            }
            let times = active
                .and_then(|(rule, _)| rule.times.as_ref())
                .unwrap_or(&self.times);
            if let Some(slot) = times
                .iter()
                .filter_map(|time| self.resolve(day, *time))
                .filter(|slot| *slot > after)
                .min()
            {
                return Ok(slot);
            }
        }
        Err("No refresh time within two years; check the calendar settings".into())
    }

    fn active(&self, frame: &str, date: Date) -> Option<(&Rule, Date)> {
        self.rules
            .iter()
            .filter(|rule| rule.frames.is_empty() || rule.frames.iter().any(|id| id == frame))
            .find_map(|rule| rule.dates.anchor(date).map(|start| (rule, start)))
    }

    fn resolve(&self, date: Date, time: Time) -> Option<Timestamp> {
        // Move a skipped time to the first valid minute. During a fold use the earlier instant once.
        let scheduled = date.to_datetime(time);
        for minutes in 0..180 {
            let local = scheduled.checked_add(minutes.minutes()).ok()?;
            let at = self.zone.to_ambiguous_timestamp(local);
            if !matches!(at.offset(), AmbiguousOffset::Gap { .. }) {
                return at.earlier().ok();
            }
        }
        None
    }
}

fn choose(
    photos: &BTreeMap<String, Photo>,
    references: &References<'_>,
    active: Option<(&Rule, Date)>,
) -> Pick {
    let rule = active.map(|(rule, _)| rule);
    // Named occasions put more weight on scene and year variety. A single required
    // subject cannot vary, but other confirmed subjects in the picture still can.
    let occasion = active
        .filter(|(rule, _)| !rule.names.is_empty())
        .map(|(_, date)| date);
    let fixed_name = rule.and_then(|rule| {
        let first = rule.names.first()?;
        rule.names
            .iter()
            .all(|name| name.eq_ignore_ascii_case(first))
            .then(|| key(first))
    });
    let mut best: Option<(&str, Match<'_>, Score)> = None;
    let mut count = 0;
    for (id, photo) in photos.iter().filter(|(_, photo)| photo.eligible) {
        let Some(matched) = Match::of(photo, rule) else {
            continue;
        };
        count += 1;
        let score = references.score(id, photo, &matched, occasion, fixed_name.as_deref());
        if best
            .as_ref()
            .is_none_or(|(_, _, old)| score.total > old.total)
        {
            best = Some((id, matched, score));
        }
    }
    let Some((id, matched, score)) = best else {
        let reason = match rule {
            Some(rule) if !rule.names.is_empty() || !rule.themes.is_empty() => {
                let filters = match (rule.names.is_empty(), rule.themes.is_empty()) {
                    (_, true) => "confirmed names",
                    (true, false) => "themes",
                    (false, false) => "confirmed names and themes",
                };
                format!(
                    "{}: no available photo matches the selected {filters}. Keep the current picture.",
                    rule.title
                )
            }
            _ => "No available photos. Keep the current picture.".into(),
        };
        return Pick {
            photo_id: None,
            reason,
        };
    };
    let title = rule.map_or("Household rotation", |rule| rule.title.as_str());
    let pool = if count == 1 {
        "The only available photo".into()
    } else {
        format!("Picked from {count} available photos")
    };
    let fit = if matched.name.is_some() || matched.theme.is_some() {
        " matching this rule"
    } else {
        ""
    };
    let mut reason = format!("{title}: {pool}{fit}.");
    if let Some(name) = matched.name {
        reason.push_str(&format!(" You tagged {name}."));
    }
    if let Some((theme, _)) = matched.theme {
        reason.push_str(&format!(" It matches the “{theme}” theme."));
    }
    let photo = &photos[id];
    if let Some(repeat) = references.repeat_reason(id, photo) {
        reason.push_str(repeat);
    } else if count > 1 {
        if let Some((event, captured)) = occasion
            .zip(photo.captured)
            .filter(|&(event, captured)| event_proximity(captured, event) > 0.0)
        {
            reason.push_str(&format!(
                " Taken {}, close to {} on the calendar.",
                captured.strftime("%B %-d, %Y"),
                event.strftime("%B %-d"),
            ));
        } else if let Some(captured) = photo.captured.filter(|_| score.year_variety > 0.0) {
            reason.push_str(&format!(
                " Taken in {}, a change from recent or upcoming picks.",
                captured.year(),
            ));
        } else if score.scene_variety >= 0.1 && !score.near_duplicate {
            reason.push_str(" The scene differs from recent or upcoming picks.");
        } else if matched.name.is_none() && photo.main_subject >= 0.1 {
            reason.push_str(if photo.main_is_cat {
                " A cat stands out in this photo."
            } else {
                " A person stands out in this photo."
            });
        } else if let Some(captured) = photo.captured {
            reason.push_str(&format!(" Taken {}.", captured.strftime("%B %-d, %Y")));
        }
    }
    Pick {
        photo_id: Some(id.to_owned()),
        reason,
    }
}

struct Match<'a> {
    name: Option<&'a str>,
    theme: Option<(&'a str, f64)>,
    subject: f64,
}

impl<'a> Match<'a> {
    fn of(photo: &Photo, rule: Option<&'a Rule>) -> Option<Self> {
        let mut matched = Self {
            name: None,
            theme: None,
            subject: photo.main_subject,
        };
        let Some(rule) = rule else {
            return Some(matched);
        };
        if !rule.names.is_empty() {
            let (name, area) = rule
                .names
                .iter()
                .filter_map(|name| {
                    photo
                        .names
                        .get(&key(name))
                        .map(|&area| (name.as_str(), area))
                })
                .max_by(|(_, a), (_, b)| a.total_cmp(b))?;
            matched.name = Some(name);
            matched.subject = area;
        }
        if !rule.themes.is_empty() {
            matched.theme = Some(
                rule.themes
                    .iter()
                    .filter_map(|name| {
                        photo
                            .themes
                            .get(&key(name))
                            .map(|&score| (name.as_str(), score))
                    })
                    .max_by(|(_, a), (_, b)| a.total_cmp(b))?,
            );
        }
        Some(matched)
    }
}

#[derive(Default)]
struct History {
    recent: Vec<String>,
    confirmed: Option<String>,
}

struct Score {
    total: f64,
    scene_variety: f64,
    year_variety: f64,
    near_duplicate: bool,
}

struct References<'a> {
    photos: BTreeMap<&'a str, f64>,
    library: &'a BTreeMap<String, Photo>,
    names: BTreeMap<&'a str, f64>,
    history: &'a BTreeMap<String, History>,
    planned: &'a BTreeMap<String, f64>,
}

impl<'a> References<'a> {
    fn new(
        frame: &str,
        history: &'a BTreeMap<String, History>,
        planned: &'a BTreeMap<String, f64>,
        library: &'a BTreeMap<String, Photo>,
    ) -> Self {
        let mut photos = BTreeMap::new();
        let mut add = |id: &'a str, weight: f64| {
            photos
                .entry(id)
                .and_modify(|prior: &mut f64| *prior = prior.max(weight))
                .or_insert(weight);
        };
        for (id, history) in history {
            if id == frame {
                for (index, photo) in (0_u32..).zip(&history.recent) {
                    add(photo, 1.0 / (1.0 + f64::from(index) / 3.0));
                }
            } else if let Some(photo) = history.recent.first() {
                add(photo, 0.9);
            }
            if let Some(confirmed) = &history.confirmed {
                add(confirmed, 0.9);
            }
        }
        for (photo, &weight) in planned {
            add(photo, weight);
        }
        let mut names = BTreeMap::new();
        for (id, &weight) in &photos {
            if let Some(photo) = library.get(*id) {
                for name in photo.names.keys() {
                    names
                        .entry(name.as_str())
                        .and_modify(|prior: &mut f64| *prior = prior.max(weight))
                        .or_insert(weight);
                }
            }
        }
        Self {
            photos,
            library,
            names,
            history,
            planned,
        }
    }

    fn repeat_reason(&self, id: &str, photo: &Photo) -> Option<&'static str> {
        if self.planned.contains_key(id) {
            Some(" This photo is also planned for another frame.")
        } else if self.photos.contains_key(id) || photo.offered_this_rotation {
            if self
                .history
                .values()
                .any(|history| history.confirmed.as_deref() == Some(id))
            {
                Some(" A frame previously confirmed displaying this photo.")
            } else {
                Some(" This photo was offered before.")
            }
        } else {
            None
        }
    }

    fn score(
        &self,
        id: &str,
        photo: &Photo,
        matched: &Match<'_>,
        occasion: Option<Date>,
        fixed_name: Option<&str>,
    ) -> Score {
        let quality =
            0.55 * matched.subject.sqrt() + 0.35 * matched.theme.map_or(0.0, |(_, score)| score);
        let exact_repeat = self.photos.get(id).copied().unwrap_or_default();
        let (mut duplicate, mut scene, mut year) = (0.0_f64, 0.0_f64, 0.0_f64);
        let (mut scene_exposure, mut year_exposure) = (0.0_f64, 0.0_f64);
        for (&other_id, &weight) in &self.photos {
            let Some(other) = self.library.get(other_id) else {
                continue;
            };
            if let Some(similarity) = photo.similarity(other) {
                if similarity >= NEAR_DUPLICATE {
                    duplicate = duplicate.max(weight);
                }
                scene_exposure = scene_exposure.max(weight);
                scene = scene.max(similarity * weight);
            }
            if let (Some(a), Some(b)) = (photo.captured, other.captured) {
                let years = f64::from(a.year().abs_diff(b.year()));
                year_exposure = year_exposure.max(weight);
                year = year.max(weight / (1.0 + years / 2.0));
            }
        }
        // Missing dates and embeddings are not evidence of variety.
        let (scene_weight, year_weight) = if occasion.is_some() {
            (0.75, 0.6)
        } else {
            (0.45, 0.35)
        };
        let scene_variety = scene_weight * (scene_exposure - scene);
        let year_variety = year_weight * (year_exposure - year);
        let proximity = occasion
            .zip(photo.captured)
            .map_or(0.0, |(event, day)| event_proximity(day, event));
        Score {
            total: quality
                + self.subject_variety(photo, fixed_name)
                + scene_variety
                + year_variety
                + 0.25 * proximity
                - (6.0 * exact_repeat)
                    .max(3.0 * duplicate)
                    .max(f64::from(photo.offered_this_rotation)),
            scene_variety,
            year_variety,
            near_duplicate: duplicate > 0.0,
        }
    }

    fn subject_variety(&self, photo: &Photo, fixed_name: Option<&str>) -> f64 {
        let (mut repetition, mut novel) = (0.0_f64, false);
        for name in photo
            .names
            .keys()
            .map(String::as_str)
            .filter(|name| Some(*name) != fixed_name)
        {
            if let Some(&weight) = self.names.get(name) {
                repetition = repetition.max(weight);
            } else {
                novel = true;
            }
        }
        if novel {
            0.7 - 0.45 * repetition
        } else {
            -0.7 * repetition
        }
    }
}

fn event_proximity(capture: Date, event: Date) -> f64 {
    let day = |date: Date| date.with().year(2000).build().map_or(0, Date::day_of_year);
    let gap = day(capture).abs_diff(day(event));
    (1.0 - f64::from(gap.min(366 - gap)) / 31.0).max(0.0)
}

#[derive(Default)]
struct Photo {
    eligible: bool,
    names: BTreeMap<String, f64>,
    // Eligible automatic scores after manual overrides.
    themes: BTreeMap<String, f64>,
    captured: Option<Date>,
    vector: Vec<f32>,
    model: String,
    main_subject: f64,
    main_is_cat: bool,
    offered_this_rotation: bool,
}

impl Photo {
    fn similarity(&self, other: &Self) -> Option<f64> {
        if self.model.is_empty()
            || self.model != other.model
            || self.vector.is_empty()
            || self.vector.len() != other.vector.len()
        {
            return None;
        }
        let dot = self
            .vector
            .iter()
            .zip(&other.vector)
            .map(|(a, b)| a * b)
            .sum::<f32>();
        Some(f64::from(dot.clamp(0.0, 1.0)))
    }
}

fn load_photos(db: &Connection) -> rusqlite::Result<BTreeMap<String, Photo>> {
    // Keep unavailable/excluded photos as comparison references, not as candidates.
    let mut photos = BTreeMap::new();
    // Remember exact repeats for a full household rotation without comparing that
    // many scene embeddings. A run of special dates shouldn't compound the penalty.
    let mut statement = db.prepare(
        "SELECT id,captured_at,embedding,model,available AND NOT excluded, id IN (
            SELECT photo_id FROM deliveries WHERE photo_id IS NOT NULL AND confirmed IS NOT 0
            ORDER BY offered_at DESC, rowid DESC
            LIMIT (SELECT count(*) FROM photos WHERE available AND NOT excluded)
         ) FROM photos",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let captured: Option<String> = row.get(1)?;
        let raw: Option<Vec<u8>> = row.get(2)?;
        photos.insert(
            row.get(0)?,
            Photo {
                captured: captured
                    .as_deref()
                    .and_then(|stamp| stamp.get(..10))
                    .and_then(|stamp| Date::strptime("%F", stamp).ok()),
                vector: raw.as_deref().map_or_else(Vec::new, embedding),
                model: row.get(3)?,
                eligible: row.get(4)?,
                offered_this_rotation: row.get(5)?,
                ..Photo::default()
            },
        );
    }
    load_regions(db, &mut photos)?;
    load_themes(db, &mut photos)?;
    Ok(photos)
}

fn load_regions(db: &Connection, photos: &mut BTreeMap<String, Photo>) -> rusqlite::Result<()> {
    let mut statement = db.prepare(
        "SELECT r.photo_id,l.name,r.w*r.h,r.kind='cat' FROM regions r LEFT JOIN labels l ON r.id=l.region_id",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        if let Some(photo) = photos.get_mut(&row.get::<_, String>(0)?) {
            let area = row.get::<_, f64>(2)?.clamp(0.0, 1.0);
            if let Some(name) = row.get::<_, Option<String>>(1)? {
                photo
                    .names
                    .entry(key(&name))
                    .and_modify(|prior| *prior = prior.max(area))
                    .or_insert(area);
            }
            if area > photo.main_subject {
                photo.main_subject = area;
                photo.main_is_cat = row.get(3)?;
            }
        }
    }
    Ok(())
}

fn load_themes(db: &Connection, photos: &mut BTreeMap<String, Photo>) -> rusqlite::Result<()> {
    let mut automatic = db.prepare(
        "SELECT s.photo_id,t.name,s.score FROM theme_scores s JOIN themes t ON t.id=s.theme_id WHERE s.score>=?1",
    )?;
    let mut rows = automatic.query([THEME_FLOOR])?;
    while let Some(row) = rows.next()? {
        if let Some(photo) = photos.get_mut(&row.get::<_, String>(0)?) {
            let score = row.get::<_, f64>(2)?.clamp(0.0, 1.0);
            photo.themes.insert(key(&row.get::<_, String>(1)?), score);
        }
    }
    // Apply overrides after scores, including explicit false. SQLite's keys are ASCII-NOCASE.
    let mut manual = db.prepare("SELECT photo_id,name,enabled FROM photo_themes")?;
    let mut rows = manual.query([])?;
    while let Some(row) = rows.next()? {
        if let Some(photo) = photos.get_mut(&row.get::<_, String>(0)?) {
            let theme = key(&row.get::<_, String>(1)?);
            if row.get::<_, bool>(2)? {
                photo.themes.insert(theme, 1.0);
            } else {
                photo.themes.remove(&theme);
            }
        }
    }
    Ok(())
}

fn load_history(db: &Connection) -> rusqlite::Result<BTreeMap<String, History>> {
    let mut statement = db.prepare(
        "WITH offers AS (
            SELECT frame_id, photo_id, confirmed,
              row_number() OVER (PARTITION BY frame_id ORDER BY offered_at DESC, rowid DESC) AS recent,
              row_number() OVER (PARTITION BY frame_id, confirmed ORDER BY offered_at DESC, rowid DESC) AS status_rank
            FROM deliveries WHERE photo_id IS NOT NULL AND confirmed IS NOT 0
         ) SELECT frame_id, photo_id, confirmed, recent FROM offers
           WHERE recent <= ?1 OR (confirmed = 1 AND status_rank = 1) ORDER BY frame_id, recent",
    )?;
    let mut rows = statement.query([RECENT_OFFERS])?;
    let mut history = BTreeMap::<String, History>::new();
    while let Some(row) = rows.next()? {
        let frame = history.entry(row.get(0)?).or_default();
        let photo: String = row.get(1)?;
        if row.get::<_, Option<bool>>(2)? == Some(true) && frame.confirmed.is_none() {
            frame.confirmed = Some(photo.clone());
        }
        if row.get::<_, i64>(3)? <= RECENT_OFFERS {
            frame.recent.push(photo);
        }
    }
    Ok(history)
}

pub(crate) fn embedding(bytes: &[u8]) -> Vec<f32> {
    let chunks = bytes.as_chunks::<4>();
    if !chunks.1.is_empty() {
        return Vec::new();
    }
    let values: Vec<_> = chunks.0.iter().copied().map(f32::from_le_bytes).collect();
    if values
        .iter()
        .all(|value| value.is_finite() && value.abs() <= 1.0)
    {
        values
    } else {
        Vec::new()
    }
}

fn key(name: &str) -> String {
    name.to_ascii_lowercase()
}

fn string_list(row: &Row<'_>, column: usize) -> Result<Vec<String>> {
    let encoded: String = row.get(column)?;
    Ok(serde_json::from_str(&encoded)?)
}

fn decode_times(encoded: &str) -> Result<Vec<Time>> {
    let times: Vec<String> = serde_json::from_str(encoded)?;
    Ok(parse_times(&times)?)
}

#[cfg(test)]
pub(crate) use tests::plan;

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::catalog::mutate;

    type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;
    const SLOT: &str = "2026-06-24T08:00:00Z";

    pub(crate) fn plan(
        db: &Connection,
        slots: &[(String, Timestamp)],
    ) -> Result<BTreeMap<String, Pick>> {
        // Tests mutate catalog rows directly; model the invalidation done by the engine.
        for (frame, wake) in slots {
            db.execute(
                "INSERT INTO frames (id,name,host,orientation,width,height,token,next_wake)
                 VALUES (?1,?1,'192.168.1.40','portrait',480,800,?1,?2)
                 ON CONFLICT(id) DO UPDATE SET next_wake=excluded.next_wake",
                params![frame, crate::timestamps::stamp(*wake)],
            )?;
            db.execute("DELETE FROM plans WHERE frame_id=?", [frame])?;
        }
        Planner::new(db)?.ensure_plans(Timestamp::MIN)?;
        slots
            .iter()
            .map(|(frame, _)| Ok((frame.clone(), saved_pick(db, frame)?)))
            .collect()
    }

    fn saved_pick(db: &Connection, frame: &str) -> rusqlite::Result<Pick> {
        db.query_row(
            "SELECT photo_id,reason FROM plans WHERE frame_id=?",
            [frame],
            |r| {
                Ok(Pick {
                    photo_id: r.get(0)?,
                    reason: r.get(1)?,
                })
            },
        )
    }

    #[test]
    fn priority_applies_only_to_selected_frames_and_annual_ranges_wrap() -> TestResult {
        let db = catalog()?;
        frame(&db, "hall")?;
        mutate(
            &db,
            &json!({"op":"rule_save", "title":"Holidays", "kind":"annual",
                "start":"2026-12-30", "end":"01-03", "frame_ids":[], "names":[], "themes":[],
                "priority":1, "cadence":2, "times":["10:00"]}),
        )?;
        mutate(
            &db,
            &json!({"op":"rule_save", "title":"Hall lunch", "kind":"once", "start":"2027-01-01",
                "frame_ids":["hall"], "names":[], "themes":[], "priority":9, "times":["12:00"]}),
        )?;
        let mut calendar = Planner::new(&db)?;
        let jan_1 = at("2027-01-01T00:00:00Z")?;
        assert_eq!(calendar.next("hall", jan_1)?, at("2027-01-01T12:00:00Z")?);
        assert_eq!(
            calendar.next("kitchen", jan_1)?,
            at("2027-01-01T10:00:00Z")?
        );
        assert_eq!(
            calendar.next("kitchen", at("2027-01-03T11:00:00Z")?)?,
            at("2027-01-04T05:00:00Z")?
        );
        Ok(())
    }

    #[test]
    fn easter_carnival_and_february_29_use_real_calendar_dates() -> TestResult {
        let anchor = |kind, start, day| -> Result<_> {
            Ok(RuleDates::parse(kind, start, None)?.anchor(Date::strptime("%F", day)?))
        };
        for (kind, day) in [
            ("easter", "2026-04-05"),
            ("easter", "2027-03-28"),
            ("carnival", "2026-02-17"),
        ] {
            assert!(anchor(kind, None, day)?.is_some());
        }
        assert!(anchor("easter", None, "2027-04-05")?.is_none());
        assert!(anchor("annual", Some("02-29"), "2027-02-28")?.is_none());
        assert!(anchor("annual", Some("02-29"), "2028-02-29")?.is_some());
        Ok(())
    }

    #[test]
    fn planner_rejects_stored_rules_that_would_silently_change_the_schedule() -> TestResult {
        for invalid in ["end='2026-06-23'", "cadence=0", "times='[]'"] {
            let db = catalog()?;
            db.execute(
                "INSERT INTO rules (title, kind, start, frame_ids, names, themes, priority)
                 VALUES ('Birthday', 'once', '2026-06-24', '[]', '[]', '[]', 1)",
                [],
            )?;
            db.execute(&format!("UPDATE rules SET {invalid}"), [])?;
            assert!(
                Planner::new(&db)?.next("hall", at(SLOT)?).is_err(),
                "accepted {invalid}"
            );
        }
        Ok(())
    }

    #[test]
    fn single_day_occasion_inherits_cadence_but_starts_on_its_own_date() -> TestResult {
        let db = catalog()?;
        db.execute_batch(
            "UPDATE config SET cadence=2, times='[\"09:00\"]';
             INSERT INTO rules (title,kind,start,frame_ids,names,themes,priority)
                VALUES ('Ana birthday','annual','06-24','[\"hall\"]','[\"Ana\"]','[]',10);",
        )?;
        let mut calendar = Planner::new(&db)?;
        let after = at("2026-06-23T09:00:00Z")?;
        assert_eq!(calendar.next("hall", after)?, at(SLOT)?);
        assert_eq!(
            calendar.next("kitchen", after)?,
            at("2026-06-25T08:00:00Z")?
        );
        Ok(())
    }

    #[test]
    fn lisbon_dst_gap_moves_forward_and_fold_runs_once() -> TestResult {
        let db = catalog()?;
        db.execute("UPDATE config SET times='[\"01:30\"]'", [])?;
        let mut calendar = Planner::new(&db)?;
        assert_eq!(
            calendar.next("hall", at("2026-03-29T00:00:00Z")?)?,
            at("2026-03-29T01:00:00Z")?
        );
        let early = calendar.next("hall", at("2026-10-25T00:00:00Z")?)?;
        assert_eq!(early, at("2026-10-25T00:30:00Z")?);
        assert_eq!(calendar.next("hall", early)?, at("2026-10-26T01:30:00Z")?);
        Ok(())
    }

    #[test]
    fn named_theme_rule_uses_confirmed_names_and_authoritative_theme_overrides() -> TestResult {
        let db = catalog()?;
        db.execute_batch(
            "INSERT INTO themes (id,name) VALUES (100,'Beach days');
             INSERT INTO rules (title,kind,start,frame_ids,names,themes,priority)
                VALUES ('Ana by the sea','annual','06-24','[]','[\"Ana\",\"Pip\"]','[\"Beach days\",\"Seaside\"]',10);",
        )?;
        for (id, name) in [
            ("valid", Some("Ana")),
            ("weak", Some("Ana")),
            ("rejected", Some("Ana")),
            ("suggestion", None),
            ("excluded", Some("Ana")),
            ("offline", Some("Ana")),
        ] {
            photo(&db, id, None, &[], name)?;
        }
        db.execute_batch(
            "UPDATE photos SET excluded=1 WHERE id='excluded';
             UPDATE photos SET available=0 WHERE id='offline';
             INSERT INTO theme_scores (photo_id,theme_id,score) VALUES
                ('valid',100,0.65),('weak',100,0.649),('rejected',100,0.99),('suggestion',100,0.9),
                ('excluded',100,0.9),('offline',100,0.9);
             INSERT INTO photo_themes VALUES ('rejected','beach DAYS',0);",
        )?;
        let slots = [("hall".to_owned(), at(SLOT)?)];
        let picked = plan(&db, &slots)?;
        assert_eq!(picked["hall"].photo_id.as_deref(), Some("valid"));
        let reason = &picked["hall"].reason;
        assert!(reason.contains("The only available photo matching this rule"));
        assert!(reason.contains("You tagged Ana"));
        assert!(reason.contains("matches the “Beach days” theme"));
        db.execute(
            "INSERT INTO photo_themes VALUES ('valid','beach days',0)",
            [],
        )?;
        let none = plan(&db, &slots)?;
        assert!(none["hall"].photo_id.is_none());
        assert!(none["hall"].reason.contains("Keep the current picture"));
        db.execute("INSERT INTO photo_themes VALUES ('weak','Seaside',1)", [])?;
        let manual = plan(&db, &slots)?;
        assert_eq!(manual["hall"].photo_id.as_deref(), Some("weak"));
        assert!(
            manual["hall"]
                .reason
                .contains("matches the “Seaside” theme")
        );
        Ok(())
    }

    #[test]
    fn batches_pick_in_wake_order_and_respect_valid_saved_plans() -> TestResult {
        let db = catalog()?;
        for id in ["first", "second", "third"] {
            photo(&db, id, None, &[], None)?;
        }
        for id in ["hall", "kitchen"] {
            frame(&db, id)?;
        }
        let afternoon = at("2026-06-24T10:00:00Z")?;
        let morning = at(SLOT)?;
        let batch = plan(
            &db,
            &[("hall".into(), afternoon), ("kitchen".into(), morning)],
        )?;
        assert_eq!(batch["kitchen"].photo_id.as_deref(), Some("first"));
        assert_eq!(batch["hall"].photo_id.as_deref(), Some("second"));
        assert!(batch["hall"].reason.contains("A person stands out"));
        let simultaneous = plan(
            &db,
            &[("kitchen".into(), morning), ("hall".into(), morning)],
        )?;
        assert_eq!(simultaneous["hall"].photo_id.as_deref(), Some("first"));
        db.execute(
            "UPDATE plans SET photo_id='first' WHERE frame_id='kitchen' AND slot=?1",
            [SLOT],
        )?;
        let missing = plan(&db, &[("hall".into(), afternoon)])?;
        assert_eq!(missing["hall"].photo_id.as_deref(), Some("second"));
        db.execute_batch(
            "DELETE FROM plans WHERE frame_id='hall';
             UPDATE frames SET next_wake='2026-06-24T11:00:00Z' WHERE id='kitchen';",
        )?;
        Planner::new(&db)?.ensure_plans(morning)?;
        assert_eq!(saved_pick(&db, "hall")?.photo_id.as_deref(), Some("first"));
        assert_eq!(
            saved_pick(&db, "kitchen")?.photo_id.as_deref(),
            Some("second")
        );
        db.execute("UPDATE photos SET excluded=1 WHERE id <> 'second'", [])?;
        let shared = plan(&db, &[("hall".into(), afternoon)])?;
        assert!(
            shared["hall"]
                .reason
                .contains("also planned for another frame")
        );
        Ok(())
    }

    #[test]
    fn repeat_explanation_distinguishes_offers_from_confirmed_displays() -> TestResult {
        let db = catalog()?;
        let slots = [("hall".into(), at(SLOT)?)];
        frame(&db, "hall")?;
        photo(&db, "photo", None, &[], None)?;
        delivery(&db, "hall", "photo", "2026-06-23T08:00:00Z", None)?;
        let offered = plan(&db, &slots)?;
        assert!(offered["hall"].reason.contains("offered before"));
        assert!(!offered["hall"].reason.contains("confirmed displaying"));
        db.execute("UPDATE deliveries SET confirmed=1", [])?;
        let confirmed = plan(&db, &slots)?;
        assert!(confirmed["hall"].reason.contains("confirmed displaying"));
        Ok(())
    }

    #[test]
    fn rotation_reaches_photos_beyond_the_recent_window() -> TestResult {
        let db = catalog()?;
        for n in 0..16 {
            photo(&db, &format!("photo-{n}"), None, &[], None)?;
        }
        let mut seen = std::collections::BTreeSet::new();
        for day in 1..=16 {
            let slot = format!("2026-06-{day:02}T08:00:00Z");
            let picks = plan(&db, &[("hall".into(), at(&slot)?)])?;
            let id = picks["hall"].photo_id.as_deref().ok_or("no pick")?;
            assert!(seen.insert(id.to_owned()), "repeated {id} on day {day}");
            delivery(&db, "hall", id, &slot, Some(true))?;
        }
        Ok(())
    }

    #[test]
    fn rotation_avoids_same_subject_and_near_duplicate_across_current_and_offered_displays()
    -> TestResult {
        let db = catalog()?;
        frame(&db, "hall")?;
        frame(&db, "kitchen")?;
        db.execute(
            "INSERT INTO plans(frame_id,slot,local_day,reason)
             VALUES('kitchen',?1,'2026-06-24','Keep the current picture')",
            [SLOT],
        )?;
        photo(&db, "a-current", None, &[1.0, 0.0, 0.0, 0.0], Some("Ana"))?;
        photo(&db, "b-offered", None, &[0.0, 1.0, 0.0, 0.0], Some("Ana"))?;
        photo(
            &db,
            "c-different-ana",
            None,
            &[0.0, 0.0, 1.0, 0.0],
            Some("Ana"),
        )?;
        photo(
            &db,
            "d-duplicate-pip",
            None,
            &[1.0, 0.0, 0.0, 0.0],
            Some("Pip"),
        )?;
        photo(
            &db,
            "e-different-pip",
            None,
            &[0.0, 0.0, 0.0, 1.0],
            Some("Pip"),
        )?;
        delivery(
            &db,
            "kitchen",
            "a-current",
            "2026-06-22T08:00:00Z",
            Some(true),
        )?;
        delivery(&db, "kitchen", "b-offered", "2026-06-23T08:00:00Z", None)?;
        delivery(
            &db,
            "hall",
            "e-different-pip",
            "2026-06-23T08:00:00Z",
            Some(false),
        )?;
        let picked = plan(&db, &[("hall".into(), at(SLOT)?)])?;
        assert_eq!(picked["hall"].photo_id.as_deref(), Some("e-different-pip"));
        delivery(
            &db,
            "hall",
            "e-different-pip",
            "2026-06-23T13:00:00Z",
            Some(true),
        )?;
        let own_recent = plan(&db, &[("hall".into(), at(SLOT)?)])?;
        assert_eq!(
            own_recent["hall"].photo_id.as_deref(),
            Some("c-different-ana")
        );
        Ok(())
    }

    #[test]
    fn theme_only_dates_and_unnamed_rotation_both_vary_scenes_and_years() -> TestResult {
        let db = catalog()?;
        frame(&db, "hall")?;
        db.execute(
            "INSERT INTO rules (title,kind,start,frame_ids,names,themes,priority)
             VALUES ('Beach weekend','annual','06-24','[]','[]','[\"Beach days\"]',10)",
            [],
        )?;
        photo(&db, "a-last", Some("2025-06-24"), &[1.0, 0.0], None)?;
        photo(&db, "b-similar", Some("2025-06-25"), &[0.88, 0.475], None)?;
        photo(
            &db,
            "c-different-scene",
            Some("2025-06-24"),
            &[0.0, 1.0],
            None,
        )?;
        photo(
            &db,
            "d-different-year",
            Some("2012-06-24"),
            &[0.0, 1.0],
            None,
        )?;
        photo(&db, "e-untagged", Some("1993-06-24"), &[0.0, 1.0], None)?;
        db.execute(
            "INSERT INTO photo_themes SELECT id,'Beach days',1 FROM photos WHERE id <> 'e-untagged'",
            [],
        )?;
        delivery(&db, "hall", "a-last", "2026-06-23T08:00:00Z", Some(true))?;
        let slots = [("hall".into(), at(SLOT)?)];
        let themed = plan(&db, &slots)?;
        assert_eq!(themed["hall"].photo_id.as_deref(), Some("d-different-year"));
        let reason = &themed["hall"].reason;
        assert!(reason.starts_with("Beach weekend: Picked from 4 available photos"));
        assert!(reason.contains("matches the “Beach days” theme"));
        assert!(reason.contains("Taken in 2012"));
        db.execute(
            "UPDATE photos SET excluded=1 WHERE id='d-different-year'",
            [],
        )?;
        let scene = plan(&db, &slots)?;
        assert_eq!(scene["hall"].photo_id.as_deref(), Some("c-different-scene"));
        assert!(scene["hall"].reason.contains("scene differs"));
        db.execute("DELETE FROM rules", [])?;
        let ordinary = plan(&db, &slots)?;
        assert_eq!(ordinary["hall"].photo_id.as_deref(), Some("e-untagged"));
        Ok(())
    }

    #[test]
    fn birthday_names_balance_people_and_a_fixed_name_still_varies_companions() -> TestResult {
        let db = catalog()?;
        frame(&db, "hall")?;
        db.execute(
            "INSERT INTO rules (title,kind,start,frame_ids,names,themes,priority)
             VALUES ('June birthdays','annual','06-24','[]','[\"Ana\",\"Pip\"]','[]',10)",
            [],
        )?;
        photo(&db, "a-last", Some("2025-06-24"), &[1.0, 0.0], Some("Ana"))?;
        photo(
            &db,
            "b-familiar",
            Some("2018-06-24"),
            &[0.0, 1.0],
            Some("Ana"),
        )?;
        photo(
            &db,
            "c-unseen",
            Some("2018-06-24"),
            &[0.0, 1.0],
            Some("Pip"),
        )?;
        delivery(&db, "hall", "a-last", "2026-06-23T08:00:00Z", Some(true))?;
        let slots = [("hall".into(), at(SLOT)?)];
        let birthday = plan(&db, &slots)?;
        assert_eq!(birthday["hall"].photo_id.as_deref(), Some("c-unseen"));
        assert!(birthday["hall"].reason.contains("You tagged Pip"));
        db.execute("UPDATE rules SET names='[\"Ana\"]'", [])?;
        let only_ana = plan(&db, &slots)?;
        assert_eq!(only_ana["hall"].photo_id.as_deref(), Some("b-familiar"));
        db.execute_batch(
            "INSERT INTO regions (id,photo_id,kind,x,y,w,h)
             VALUES ('another-face','c-unseen','person',0.5,0.5,0.4,0.4);
             INSERT INTO labels VALUES ('another-face','Ana');",
        )?;
        let companion = plan(&db, &slots)?;
        assert_eq!(companion["hall"].photo_id.as_deref(), Some("c-unseen"));
        assert!(companion["hall"].reason.contains("You tagged Ana"));
        Ok(())
    }

    #[test]
    fn birthday_prefers_a_different_scene_and_capture_year_near_the_event_date() -> TestResult {
        let db = catalog()?;
        frame(&db, "hall")?;
        db.execute(
            "INSERT INTO rules (title,kind,start,frame_ids,names,themes,priority)
              VALUES ('Ana birthday','annual','06-24','[]','[\"Ana\"]','[]',10)",
            [],
        )?;
        photo(&db, "a-last", Some("2025-06-24"), &[1.0, 0.0], Some("Ana"))?;
        photo(&db, "b-burst", Some("2025-06-24"), &[1.0, 0.0], Some("Ana"))?;
        photo(
            &db,
            "c-same-year",
            Some("2025-06-24"),
            &[0.0, 1.0],
            Some("Ana"),
        )?;
        photo(
            &db,
            "d-older-off-date",
            Some("2012-01-03"),
            &[0.0, 1.0],
            Some("Ana"),
        )?;
        photo(
            &db,
            "e-older-on-date",
            Some("2012-06-25"),
            &[0.0, 1.0],
            Some("Ana"),
        )?;
        photo(
            &db,
            "f-unmatched",
            Some("2012-06-24"),
            &[0.0, 1.0],
            Some("Pip"),
        )?;
        delivery(&db, "hall", "a-last", "2026-06-23T08:00:00Z", Some(true))?;
        let picked = plan(&db, &[("hall".into(), at(SLOT)?)])?;
        assert_eq!(picked["hall"].photo_id.as_deref(), Some("e-older-on-date"));
        let reason = &picked["hall"].reason;
        assert!(reason.contains("You tagged Ana"));
        assert!(reason.contains("Taken June 25, 2012"));
        assert!(reason.contains("close to June 24"));
        photo(&db, "aa-no-metadata", None, &[], Some("Ana"))?;
        db.execute(
            "UPDATE photos SET available=0 WHERE id='e-older-on-date'",
            [],
        )?;
        let next = plan(&db, &[("hall".into(), at(SLOT)?)])?;
        assert_eq!(next["hall"].photo_id.as_deref(), Some("d-older-off-date"));
        assert!(!next["hall"].reason.contains("close to June 24"));
        Ok(())
    }

    fn catalog() -> rusqlite::Result<Connection> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("schema.sql"))?;
        Ok(db)
    }

    fn at(value: &str) -> std::result::Result<Timestamp, jiff::Error> {
        value.parse()
    }

    fn frame(db: &Connection, id: &str) -> rusqlite::Result<usize> {
        db.execute(
            "INSERT INTO frames (id,name,host,orientation,width,height,token,next_wake)
             VALUES (?1,?1,'192.168.1.40','portrait',480,800,?1,?2)",
            params![id, SLOT],
        )
    }

    fn photo(
        db: &Connection,
        id: &str,
        date: Option<&str>,
        vector: &[f32],
        name: Option<&str>,
    ) -> rusqlite::Result<()> {
        let bytes: Vec<_> = vector
            .iter()
            .flat_map(|component| component.to_le_bytes())
            .collect();
        db.execute(
            "INSERT INTO photos (id,width,height,thumb,source,captured_at,embedding,model)
             VALUES (?1,480,800,?1,?1,?2,?3,'fixture')",
            params![id, date, bytes],
        )?;
        db.execute(
            "INSERT INTO regions (id,photo_id,kind,x,y,w,h,suggested_name)
             VALUES ('r-' || ?1,?1,'person',0.1,0.1,0.4,0.4,'Ana')",
            [id],
        )?;
        if let Some(name) = name {
            db.execute(
                "INSERT INTO labels VALUES ('r-' || ?1,?2)",
                params![id, name],
            )?;
        }
        Ok(())
    }

    fn delivery(
        db: &Connection,
        frame: &str,
        photo: &str,
        when: &str,
        confirmed: Option<bool>,
    ) -> rusqlite::Result<usize> {
        db.execute(
            "INSERT INTO deliveries (frame_id,slot,pull_id,photo_id,offered_at,next_wake,confirmed,expires_at,reason,width,height,orientation)
             VALUES (?1,?2,?2,?3,?2,?2,?4,?2,'Earlier selection',480,800,'portrait')",
            params![frame, when, photo, confirmed],
        )
    }
}
