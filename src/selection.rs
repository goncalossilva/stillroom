//! Calendar eligibility comes first; novelty is only compared inside the eligible set.
mod explanation;
mod replay;

pub(crate) use replay::refresh_explanations;

use std::collections::BTreeMap;

use jiff::{
    Timestamp, ToSpan,
    civil::{Date, Time, date},
    tz::{AmbiguousOffset, TimeZone},
};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::calendar::{Cadence, RuleDates, parse_times, parse_timezone};
use crate::catalog::{self, RULE_ORDER};
use crate::device::{CropRect, CropSubject, cover_crop};
use crate::engine::StoreResult as Result;

// Minimum image/text cosine for automatic theme eligibility, not a probability.
pub(crate) const THEME_FLOOR: f64 = 0.65;
const RECENT_OFFERS: i64 = 12;
const NEAR_DUPLICATE: f64 = 0.92;

/// Coordinate previews and wakes using one calendar per transaction. Cached previews
/// still use the calendar for diagnostics but don't need to rerank the library.
pub(crate) struct Planner<'db> {
    db: &'db Connection,
    zone: TimeZone,
    calendar: Option<Calendar>,
}

impl<'db> Planner<'db> {
    pub(crate) fn new(db: &'db Connection) -> Result<Self> {
        let zone: String = db.query_row("SELECT timezone FROM config WHERE id=1", [], |row| {
            row.get(0)
        })?;
        Ok(Self {
            db,
            zone: parse_timezone(&zone)?,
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

    pub(crate) fn local_date(&self, at: Timestamp) -> Date {
        self.zone.to_datetime(at).date()
    }

    pub(crate) fn rule_id(&mut self, frame: &str, day: Date) -> Result<Option<i64>> {
        Ok(self.calendar()?.active(frame, day).map(|(rule, _)| rule.id))
    }

    pub(crate) fn next(&mut self, frame: &str, after: Timestamp) -> Result<Timestamp> {
        self.calendar()?.next(frame, after)
    }

    fn calendar(&mut self) -> Result<&Calendar> {
        Ok(match &mut self.calendar {
            Some(calendar) => calendar,
            empty => empty.insert(Calendar::load(self.db, self.zone.clone())?),
        })
    }
}

#[derive(Default)]
struct PlanBatch {
    pending: Vec<PendingPlan>,
    cached: Vec<(String, Panel)>,
}

struct PendingPlan {
    frame: String,
    wake: String,
    at: Timestamp,
    day: Date,
    panel: Panel,
}

struct Panel {
    size: (u32, u32),
    orientation: String,
}

impl PlanBatch {
    fn load(db: &Connection, zone: &TimeZone, now: Timestamp) -> Result<Self> {
        let mut query = db.prepare(
            "SELECT f.id,f.next_wake,p.local_day,p.photo_id,f.width,f.height,f.orientation
             FROM frames f LEFT JOIN plans p ON p.frame_id=f.id AND p.slot=f.next_wake",
        )?;
        let mut rows = query.query([])?;
        let mut batch = Self::default();
        while let Some(row) = rows.next()? {
            let wake: String = row.get(1)?;
            let at = crate::timestamps::parse(&wake)?.max(now);
            let day = zone.to_datetime(at).date();
            let panel = Panel {
                size: (row.get(4)?, row.get(5)?),
                orientation: row.get(6)?,
            };
            // A late frame can cross a calendar boundary even when its wake hasn't changed.
            let saved_day: Option<String> = row.get(2)?;
            if saved_day.as_deref() == Some(&day.to_string()) {
                if let Some(photo) = row.get::<_, Option<String>>(3)? {
                    batch.cached.push((photo, panel));
                }
            } else {
                batch.pending.push(PendingPlan {
                    frame: row.get(0)?,
                    wake,
                    at,
                    day,
                    panel,
                });
            }
        }
        Ok(batch)
    }

    fn save(mut self, db: &Connection, calendar: &Calendar) -> Result<()> {
        let photos = load_photos(db)?;
        let history = load_history(db)?;
        let mut planned = Planned::default();
        for (id, panel) in self.cached {
            planned.add(id, 0.9, &panel, &photos);
        }
        let mut save = db.prepare(
            "INSERT OR REPLACE INTO plans(frame_id,slot,local_day,photo_id,reason) VALUES(?,?,?,?,?)",
        )?;
        // Pick in wake-time order, breaking simultaneous wakes by stable frame ID.
        self.pending
            .sort_unstable_by(|a, b| a.at.cmp(&b.at).then_with(|| a.frame.cmp(&b.frame)));
        for PendingPlan {
            frame,
            wake,
            day,
            panel,
            ..
        } in self.pending
        {
            let active = calendar.active(&frame, day);
            let references = References::new(&frame, &history, &planned, &photos);
            let pick = choose(&photos, &references, active, &panel);
            save.execute(params![
                frame,
                wake,
                day.to_string(),
                pick.photo_id,
                pick.reason
            ])?;
            if let Some(id) = pick.photo_id {
                planned.add(id, 1.0, &panel, &photos);
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct Planned<'a> {
    photos: BTreeMap<String, f64>,
    names: BTreeMap<&'a str, f64>,
}

impl<'a> Planned<'a> {
    fn add(
        &mut self,
        id: String,
        weight: f64,
        panel: &Panel,
        library: &'a BTreeMap<String, Photo>,
    ) {
        if let Some(photo) = library.get(&id) {
            let visible = photo.visible_subjects(panel);
            for (&name, &area) in &visible.names {
                add_weight(&mut self.names, name, weight * visible.name_weight(area));
            }
        }
        add_weight(&mut self.photos, id, weight);
    }
}

pub(crate) struct Pick {
    pub(crate) photo_id: Option<String>,
    pub(crate) reason: String,
}

struct Calendar {
    zone: TimeZone,
    cadence: Cadence,
    origin: Date,
    times: Vec<Time>,
    rules: Vec<Rule>,
}

struct Rule {
    id: i64,
    title: String,
    dates: RuleDates,
    frames: Vec<String>,
    names: Vec<String>,
    themes: Vec<String>,
    cadence: Option<Cadence>,
    times: Option<Vec<Time>>,
}

impl Calendar {
    fn load(db: &Connection, zone: TimeZone) -> Result<Self> {
        let (interval, unit, times, anchor): (i64, String, String, Option<String>) = db.query_row(
            "SELECT cadence,cadence_unit,times,hourly_anchor FROM config WHERE id=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        let times = decode_times(&times)?;
        let cadence = Cadence::parse(Some(interval), &unit, times.len())?
            .ok_or("Missing household interval")?;
        let origin = match cadence {
            // Household day intervals count civil days: January 1, 1 CE is day one.
            Cadence::Days(_) => date(0, 12, 31),
            Cadence::Hours(_) => anchor.ok_or("Missing hourly start date")?.parse()?,
        };
        let mut statement = db.prepare(&format!(
            "SELECT title,kind,start,end,frame_ids,names,themes,cadence,times,cadence_unit,id
             FROM rules {RULE_ORDER}",
        ))?;
        let mut rows = statement.query([])?;
        let mut rules = Vec::new();
        while let Some(row) = rows.next()? {
            let title: String = row.get(0)?;
            let kind: String = row.get(1)?;
            let start: Option<String> = row.get(2)?;
            let end: Option<String> = row.get(3)?;
            let dates = RuleDates::parse(&kind, start.as_deref(), end.as_deref())
                .map_err(|why| format!("Rule '{title}': {why}"))?;
            let times = row
                .get::<_, Option<String>>(8)?
                .as_deref()
                .map(decode_times)
                .transpose()?;
            let cadence = Cadence::parse(
                row.get(7)?,
                &row.get::<_, String>(9)?,
                times.as_ref().map_or(0, Vec::len),
            )?;
            rules.push(Rule {
                id: row.get(10)?,
                title,
                dates,
                frames: string_list(row, 4)?,
                names: string_list(row, 5)?,
                themes: string_list(row, 6)?,
                cadence,
                times,
            });
        }
        Ok(Self {
            zone,
            cadence,
            origin,
            times,
            rules,
        })
    }

    fn next(&self, frame: &str, after: Timestamp) -> Result<Timestamp> {
        let today = self.zone.to_datetime(after).date();
        for offset in 0..=730 {
            let Ok(day) = today.checked_add(offset.days()) else {
                break;
            };
            let (cadence, origin, times) = self.schedule(frame, day);
            let days = i64::from((day - origin).get_days());
            let next = |time| self.resolve(day, time).filter(|slot| *slot > after);
            match cadence {
                Cadence::Days(every) if days.rem_euclid(every) == 0 => {
                    if let Some(slot) = times.iter().copied().filter_map(next).min() {
                        return Ok(slot);
                    }
                }
                Cadence::Hours(every) => {
                    // Count local clock hours from the start, not from the last pull.
                    // A late wake must not shift subsequent slots or the next day's phase.
                    let start = times[0];
                    for hour in 0..24 {
                        let elapsed = days * 24 + i64::from(hour - start.hour());
                        if elapsed >= 0
                            && elapsed % every == 0
                            && let Some(slot) = next(Time::new(hour, start.minute(), 0, 0)?)
                        {
                            return Ok(slot);
                        }
                    }
                }
                Cadence::Days(_) => {}
            }
        }
        Err("No refresh time within two years; check the calendar settings".into())
    }

    fn schedule(&self, frame: &str, day: Date) -> (Cadence, Date, &[Time]) {
        let household = (self.cadence, self.origin, self.times.as_slice());
        let Some((rule, start)) = self.active(frame, day) else {
            return household;
        };
        let cadence = match (rule.cadence, self.cadence) {
            (Some(override_cadence), _) => override_cadence,
            (None, Cadence::Days(days)) => Cadence::Days(days),
            // A filter alone doesn't restart an hourly cycle. Explicit local times
            // replace it rather than creating one independent cycle per time.
            (None, Cadence::Hours(_)) if rule.times.is_none() => return household,
            (None, Cadence::Hours(_)) => Cadence::Days(1),
        };
        (cadence, start, rule.times.as_deref().unwrap_or(&self.times))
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
    panel: &Panel,
) -> Pick {
    let rule = active.map(|(rule, _)| rule);
    // Named occasions put more weight on scene and year variety. A single required
    // subject cannot vary, but other named subjects in the picture still can.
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
    let mut best: Option<Candidate<'_>> = None;
    let mut second: Option<Candidate<'_>> = None;
    for (id, photo) in photos.iter().filter(|(_, photo)| photo.eligible) {
        let Some(matched) = Match::of(photo, rule, panel) else {
            continue;
        };
        let score = references.score(id, photo, &matched, occasion, fixed_name.as_deref());
        let candidate = Candidate {
            id,
            photo,
            matched,
            score,
        };
        // Strict comparisons preserve photo ID order for both places on a tie.
        if best.as_ref().is_none_or(|first| candidate.beats(first)) {
            second = best.replace(candidate);
        } else if second.as_ref().is_none_or(|next| candidate.beats(next)) {
            second = Some(candidate);
        }
    }
    let Some(best) = best else {
        let reason = match rule {
            Some(rule) if !rule.names.is_empty() || !rule.themes.is_empty() => {
                let filters = match (rule.names.is_empty(), rule.themes.is_empty()) {
                    (_, true) => "names",
                    (true, false) => "themes",
                    (false, false) => "names and themes",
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
    Pick {
        photo_id: Some(best.id.to_owned()),
        reason: explanation::explain(
            &best,
            second.as_ref(),
            references,
            rule,
            occasion,
            fixed_name.as_deref(),
        ),
    }
}

struct Candidate<'a> {
    id: &'a str,
    photo: &'a Photo,
    matched: Match<'a>,
    score: Score<'a>,
}

impl Candidate<'_> {
    fn beats(&self, other: &Self) -> bool {
        self.score.total() > other.score.total()
    }
}

struct Match<'a> {
    name: Option<(&'a str, bool)>,
    theme: Option<(&'a str, f64)>,
    subject_prominence: f64,
    visible: VisibleSubjects<'a>,
}

impl<'a> Match<'a> {
    fn of(photo: &'a Photo, rule: Option<&'a Rule>, panel: &Panel) -> Option<Self> {
        let names = rule.map_or(&[][..], |rule| rule.names.as_slice());
        let themes = rule.map_or(&[][..], |rule| rule.themes.as_slice());
        let theme = if themes.is_empty() {
            None
        } else {
            Some(
                themes
                    .iter()
                    .filter_map(|name| {
                        photo
                            .themes
                            .get(&key(name))
                            .map(|&score| (name.as_str(), score))
                    })
                    .max_by(|(_, a), (_, b)| a.total_cmp(b))?,
            )
        };
        // Calendar names match labels and current suggestions in the full photo.
        // The crop only influences ranking once a photo is eligible.
        if !names.is_empty()
            && !names
                .iter()
                .any(|name| photo.names.contains_key(&key(name)))
        {
            return None;
        }
        let visible = photo.visible_subjects(panel);
        let named = names
            .iter()
            .filter_map(|name| {
                let folded = key(name);
                let original = photo.names.get(&folded)?;
                let shown = visible
                    .names
                    .get(folded.as_str())
                    .copied()
                    .unwrap_or_default();
                Some((name.as_str(), shown, original))
            })
            .max_by(|(_, a, original_a), (_, b, original_b)| {
                a.total_cmp(b)
                    .then_with(|| original_a.area.total_cmp(&original_b.area))
            });
        let (name, subject_prominence) = named.map_or_else(
            || (None, visible.lead().1),
            |(name, area, original)| (Some((name, original.tagged)), area.sqrt()),
        );
        Some(Self {
            name,
            theme,
            subject_prominence,
            visible,
        })
    }
}

struct History {
    recent: Vec<String>,
    confirmed: Option<String>,
}

struct Score<'a> {
    prominence: f64,
    theme: f64,
    novelty: Strongest<'a>,
    repetition: Strongest<'a>,
    scene: f64,
    closest_scene: Option<&'a str>,
    year: f64,
    proximity: f64,
    preference: f64,
    penalty: f64,
    repeat: Repeat<'a>,
}

impl Score<'_> {
    fn total(&self) -> f64 {
        self.prominence
            + self.theme
            + (self.novelty.weight - self.repetition.weight)
            + self.scene
            + self.year
            + self.proximity
            + self.preference
            - self.penalty
    }
}

enum Repeat<'a> {
    Exact,
    Similar(&'a str),
    Rotation,
}

/// Keep the photo or subject responsible for a maximum, not just its weight.
#[derive(Default)]
struct Strongest<'a> {
    key: Option<&'a str>,
    weight: f64,
}

impl<'a> Strongest<'a> {
    fn consider(&mut self, key: &'a str, weight: f64) {
        if weight > self.weight {
            self.key = Some(key);
            self.weight = weight;
        }
    }
}

struct References<'a> {
    photos: BTreeMap<&'a str, f64>,
    library: &'a BTreeMap<String, Photo>,
    historical_names: BTreeMap<&'a str, f64>,
    history: &'a BTreeMap<String, History>,
    recent: &'a [String],
    planned: &'a Planned<'a>,
    legacy_preferences: bool,
}

impl<'a> References<'a> {
    fn new(
        frame: &str,
        history: &'a BTreeMap<String, History>,
        planned: &'a Planned<'a>,
        library: &'a BTreeMap<String, Photo>,
    ) -> Self {
        let mut photos = BTreeMap::new();
        for (id, history) in history {
            if id == frame {
                for (index, photo) in (0_u32..).zip(&history.recent) {
                    add_weight(
                        &mut photos,
                        photo.as_str(),
                        1.0 / (1.0 + (f64::from(index) / 3.0).powi(2)),
                    );
                }
            } else if let Some(photo) = history.recent.first() {
                add_weight(&mut photos, photo.as_str(), 0.9);
            }
            if let Some(confirmed) = &history.confirmed {
                add_weight(&mut photos, confirmed.as_str(), 0.9);
            }
        }
        let mut historical_names = BTreeMap::new();
        for (id, &weight) in &photos {
            if let Some(photo) = library.get(*id) {
                for name in photo.names.keys() {
                    add_weight(&mut historical_names, name.as_str(), weight);
                }
            }
        }
        for (photo, &weight) in &planned.photos {
            add_weight(&mut photos, photo.as_str(), weight);
        }
        Self {
            photos,
            library,
            historical_names,
            history,
            recent: history.get(frame).map_or(&[], |h| &h.recent),
            planned,
            legacy_preferences: false,
        }
    }

    fn score<'p>(
        &'p self,
        id: &str,
        photo: &Photo,
        matched: &Match<'p>,
        occasion: Option<Date>,
        fixed_name: Option<&str>,
    ) -> Score<'p> {
        let exact_repeat = 6.0 * self.photos.get(id).copied().unwrap_or_default();
        let bonus = matched
            .visible
            .preference_bonus(|name| self.preference_exposure(name, fixed_name));
        let rotation = photo.rotation_penalty(bonus);
        let (mut duplicate, mut scene) = (Strongest::default(), Strongest::default());
        let mut year = 0.0_f64;
        let (mut scene_exposure, mut year_exposure) = (0.0_f64, 0.0_f64);
        for (&other_id, &weight) in &self.photos {
            let Some(other) = self.library.get(other_id) else {
                continue;
            };
            if let Some(similarity) = photo.similarity(other) {
                if similarity >= NEAR_DUPLICATE {
                    duplicate.consider(other_id, weight);
                }
                scene_exposure = scene_exposure.max(weight);
                scene.consider(other_id, similarity * weight);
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
        let scene_variety = scene_weight * (scene_exposure - scene.weight);
        let year_variety = year_weight * (year_exposure - year);
        let proximity = occasion
            .zip(photo.captured)
            .map_or(0.0, |(event, day)| event_proximity(day, event));
        let similar = 3.0 * duplicate.weight;
        let (penalty, repeat) = if exact_repeat >= similar && exact_repeat >= rotation {
            (exact_repeat, Repeat::Exact)
        } else if let Some(id) = duplicate.key
            && similar >= rotation
        {
            (similar, Repeat::Similar(id))
        } else {
            (rotation, Repeat::Rotation)
        };
        let (novelty, repetition) = self.subject_variety(&matched.visible, fixed_name);
        Score {
            prominence: 0.55 * matched.subject_prominence,
            theme: 0.35 * matched.theme.map_or(0.0, |(_, score)| score),
            novelty,
            repetition,
            scene: scene_variety,
            closest_scene: scene.key,
            year: year_variety,
            proximity: 0.25 * proximity,
            preference: bonus,
            penalty,
            repeat,
        }
    }

    fn preference_exposure(&self, name: &str, fixed_name: Option<&str>) -> f64 {
        if self.legacy_preferences || Some(name) == fixed_name {
            return 0.0;
        }
        let history = self.historical_names.get(name).copied().unwrap_or_default();
        let planned = self.planned.names.get(name).copied().unwrap_or_default();
        history.max(planned)
    }

    fn subject_variety<'p>(
        &self,
        visible: &VisibleSubjects<'p>,
        fixed_name: Option<&str>,
    ) -> (Strongest<'p>, Strongest<'p>) {
        let (mut novelty, mut repetition) = (Strongest::default(), Strongest::default());
        for (&name, &area) in &visible.names {
            if Some(name) == fixed_name {
                continue;
            }
            let prominence = visible.name_weight(area);
            let planned = self.planned.names.get(name).copied().unwrap_or_default();
            let historical = self.historical_names.get(name).copied();
            repetition.consider(
                name,
                prominence * planned.max(historical.unwrap_or_default()),
            );
            if historical.is_none() {
                // A tiny companion in another plan isn't a full repeat of this lead.
                novelty.consider(name, prominence * (1.0 - planned));
            }
        }
        // A small new companion can't cancel out a familiar lead. Even maximum
        // novelty and subject quality can't outweigh the rotation penalty alone.
        novelty.weight *= 0.4;
        repetition.weight *= 0.7;
        (novelty, repetition)
    }
}

fn add_weight<K: Ord>(weights: &mut BTreeMap<K, f64>, key: K, weight: f64) {
    weights
        .entry(key)
        .and_modify(|prior| *prior = prior.max(weight))
        .or_insert(weight);
}

fn event_proximity(capture: Date, event: Date) -> f64 {
    let day = |date: Date| date.with().year(2000).build().map_or(0, Date::day_of_year);
    let gap = day(capture).abs_diff(day(event));
    (1.0 - f64::from(gap.min(366 - gap)) / 31.0).max(0.0)
}

#[derive(Default)]
struct Photo {
    eligible: bool,
    names: BTreeMap<String, PhotoName>,
    regions: Vec<Region>,
    size: (u32, u32),
    // Eligible automatic scores after manual overrides.
    themes: BTreeMap<String, f64>,
    captured: Option<Date>,
    filename_date: bool,
    vector: Vec<f32>,
    model: String,
    offers_this_rotation: u32,
    rotation_age: f64,
    last_offer: Option<i64>,
}

#[derive(Default)]
struct PhotoName {
    display: String,
    area: f64,
    tagged: bool,
}

struct Region {
    subject: CropSubject,
    name: Option<String>,
    is_cat: bool,
    preference: Option<Preference>,
}

#[derive(Clone, Copy)]
enum Preference {
    MoreOften,
    Favorite,
}

impl Preference {
    fn strength(self) -> f64 {
        match self {
            Self::MoreOften => 0.4,
            Self::Favorite => 0.8,
        }
    }
}

impl Photo {
    fn rotation_penalty(&self, bonus: f64) -> f64 {
        // Only ease the household penalty in the second half of a rotation.
        // Recent exact and near-duplicate penalties still apply in full.
        let relaxation = (2.0 * self.rotation_age - 1.0).clamp(0.0, 1.0);
        f64::from(self.offers_this_rotation.min(2)) * (1.0 - bonus * relaxation)
    }

    fn visible_subjects(&self, panel: &Panel) -> VisibleSubjects<'_> {
        let mut visible = VisibleSubjects::default();
        if self.regions.is_empty() {
            return visible;
        }
        let crop = cover_crop(
            self.size,
            panel.size,
            &panel.orientation,
            self.regions.iter().map(|region| &region.subject),
        )
        // Missing/invalid geometry must not stop previewing a plan.
        .unwrap_or(CropRect {
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
        });
        for region in &self.regions {
            let CropRect { x, y, w, h } = region.subject.rect;
            if ![x, y, w, h].into_iter().all(f64::is_finite) {
                continue;
            }
            let overlap = |start: f64, length: f64, edge: f64, span: f64| {
                let (end, far) = (start + length, edge + span);
                if start >= edge && end <= far {
                    length.max(0.0)
                } else {
                    (end.min(far) - start.max(edge)).max(0.0)
                }
            };
            let area = (overlap(x, w, crop.x, crop.w) * overlap(y, h, crop.y, crop.h)
                / (crop.w * crop.h))
                .min(1.0);
            if area > 0.0 {
                if let Some(name) = region.name.as_deref() {
                    add_weight(&mut visible.names, name, area);
                    if let Some(preference) = region.preference {
                        // Count each subject once, even in a collage or a reflection.
                        let (_, largest) = visible
                            .preferred
                            .entry((name, region.is_cat))
                            .or_insert((preference, area));
                        *largest = largest.max(area);
                    }
                }
                if area > visible.main_subject {
                    visible.main_subject = area;
                    visible.main_is_cat = region.is_cat;
                }
            }
        }
        visible
    }

    fn comparable_to(&self, other: &Self) -> bool {
        !self.model.is_empty()
            && self.model == other.model
            && !self.vector.is_empty()
            && self.vector.len() == other.vector.len()
    }

    fn similarity(&self, other: &Self) -> Option<f64> {
        if !self.comparable_to(other) {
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

#[derive(Default)]
struct VisibleSubjects<'a> {
    names: BTreeMap<&'a str, f64>,
    main_subject: f64,
    main_is_cat: bool,
    preferred: BTreeMap<(&'a str, bool), (Preference, f64)>,
}

impl VisibleSubjects<'_> {
    fn preference_bonus(&self, exposure: impl Fn(&str) -> f64) -> f64 {
        let preference: f64 = self
            .preferred
            .iter()
            .map(|(&(name, _), &entry)| self.preference_weight(entry, exposure(name)))
            .sum();
        0.9 * preference.min(1.0)
    }

    fn preference_weight(&self, (setting, area): (Preference, f64), exposure: f64) -> f64 {
        // Ease the square-root lift for smaller subjects that already came up.
        // A full-size lead keeps its bonus; older appearances have less effect.
        let size = (area / self.main_subject.max(0.0625)).sqrt();
        setting.strength() * size * (1.0 - exposure * (1.0 - size))
    }

    fn lead(&self) -> (Option<&str>, f64) {
        // Unidentified subjects still contribute, but size alone gets less credit.
        let unnamed = 0.25 * self.main_subject.sqrt();
        if let Some((&name, &area)) = self.names.iter().max_by(|a, b| a.1.total_cmp(b.1)) {
            let prominence = self.named_prominence(area);
            if prominence >= unnamed {
                return (Some(name), prominence);
            }
        }
        (None, unnamed)
    }

    fn name_weight(&self, area: f64) -> f64 {
        (2.0 * self.named_prominence(area)).min(1.0)
    }

    fn named_prominence(&self, area: f64) -> f64 {
        // Discount a named companion by its size relative to the main
        // subject, even if that main subject is unidentified.
        if self.main_subject > 0.0 {
            area.sqrt() * (area / self.main_subject)
        } else {
            0.0
        }
    }
}

fn load_photos(db: &Connection) -> rusqlite::Result<BTreeMap<String, Photo>> {
    // Keep unavailable/excluded photos as comparison references, not as candidates.
    let mut photos = BTreeMap::new();
    // Limit before grouping: every offer takes one slot in the household rotation.
    let mut statement = db.prepare(
        "WITH pool AS (SELECT count(*) AS size FROM photos WHERE available AND NOT excluded),
         rotation AS (
            SELECT photo_id,row_number() OVER (ORDER BY offered_at DESC, rowid DESC) AS position
            FROM deliveries WHERE photo_id IS NOT NULL AND confirmed IS NOT 0
            ORDER BY offered_at DESC, rowid DESC LIMIT (SELECT size FROM pool)
         ), counts AS (
            SELECT photo_id,count(*) AS offers,min(position) AS last_offer,
                   1.0 * min(position) / (SELECT size FROM pool) AS age
            FROM rotation GROUP BY photo_id
         )
         SELECT id,coalesce(date_override, CASE WHEN date_source IS NULL OR date_source IN ('camera','filename')
                                                THEN captured_at END),
                embedding,model,available AND NOT excluded,coalesce(offers,0),width,height,
                date_override IS NULL AND date_source IS 'filename',coalesce(age,0),last_offer
         FROM photos LEFT JOIN counts ON photo_id=id",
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
                offers_this_rotation: row.get(5)?,
                size: (row.get(6)?, row.get(7)?),
                filename_date: row.get(8)?,
                rotation_age: row.get(9)?,
                last_offer: row.get(10)?,
                ..Photo::default()
            },
        );
    }
    load_regions(db, &mut photos)?;
    load_themes(db, &mut photos)?;
    Ok(photos)
}

fn load_regions(db: &Connection, photos: &mut BTreeMap<String, Photo>) -> rusqlite::Result<()> {
    let mut statement = db.prepare(&format!(
        "SELECT r.*,p.preference FROM ({}) r LEFT JOIN subject_preferences p
         ON p.kind=r.kind AND p.name=r.name ORDER BY r.photo_id,r.id",
        catalog::CROP_REGIONS
    ))?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        if let Some(photo) = photos.get_mut(&row.get::<_, String>("photo_id")?) {
            let subject = catalog::crop_subject(row)?;
            let rect = subject.rect;
            let tagged = row.get::<_, bool>("tagged")?;
            let name = row.get::<_, Option<String>>("name")?.map(|display| {
                let name = key(&display);
                let original = photo.names.entry(name.clone()).or_default();
                if !original.tagged {
                    original.display = display;
                }
                original.area = original.area.max((rect.w * rect.h).clamp(0.0, 1.0));
                original.tagged |= tagged;
                name
            });
            photo.regions.push(Region {
                subject,
                name,
                is_cat: row.get("cat")?,
                preference: match row.get::<_, Option<String>>("preference")?.as_deref() {
                    Some("more_often") => Some(Preference::MoreOften),
                    Some("favorite") => Some(Preference::Favorite),
                    _ => None,
                },
            });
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
    let mut frames = db.prepare("SELECT id FROM frames")?;
    let mut recent_offers = db.prepare(
        "SELECT photo_id FROM deliveries
         WHERE frame_id=?1 AND photo_id IS NOT NULL AND confirmed IS NOT 0
         ORDER BY offered_at DESC,rowid DESC LIMIT ?2",
    )?;
    let mut latest_confirmation = db.prepare(
        "SELECT photo_id FROM deliveries
         WHERE frame_id=?1 AND photo_id IS NOT NULL AND confirmed=1
         ORDER BY offered_at DESC,rowid DESC LIMIT 1",
    )?;
    let mut history = BTreeMap::new();
    let mut frames = frames.query([])?;
    while let Some(row) = frames.next()? {
        let id: String = row.get(0)?;
        let recent = recent_offers
            .query_map(params![id, RECENT_OFFERS], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let confirmed = latest_confirmation
            .query_row([&id], |row| row.get(0))
            .optional()?;
        if !recent.is_empty() {
            history.insert(id, History { recent, confirmed });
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
    fn rule_order_preserves_legacy_ties_and_changes_the_winning_rule() -> TestResult {
        let db = catalog()?;
        frame(&db, "hall")?;
        db.execute_batch(
            r#"INSERT INTO rules (id,title,kind,start,end,frame_ids,names,themes,priority,cadence,times)
               VALUES (1,'Holidays','annual','12-30','01-03','[]','[]','[]',1,2,'["10:00"]'),
                      (2,'Hall lunch','once','2027-01-01',NULL,'["hall"]','["Ana"]','[]',9,NULL,'["12:00"]'),
                      (3,'Hall afternoon','once','2027-01-01',NULL,'["hall"]','["Pip"]','[]',9,NULL,'["13:00"]');"#,
        )?;
        photo(&db, "ana", None, &[1.0, 0.0], Some("Ana"))?;
        photo(&db, "pip", None, &[0.0, 1.0], Some("Pip"))?;
        let mut planner = Planner::new(&db)?;
        let jan_1 = at("2027-01-01T00:00:00Z")?;
        assert_eq!(planner.next("hall", jan_1)?, at("2027-01-01T12:00:00Z")?);
        assert_eq!(planner.next("kitchen", jan_1)?, at("2027-01-01T10:00:00Z")?);
        assert_eq!(
            planner.next("kitchen", at("2027-01-03T11:00:00Z")?)?,
            at("2027-01-04T04:00:00Z")?
        );
        planner.ensure_plans(jan_1)?;
        assert_eq!(saved_pick(&db, "hall")?.photo_id.as_deref(), Some("ana"));

        mutate(
            &db,
            &json!({"op":"rule_order", "previous":[2,3,1], "ids":[3,1,2]}),
        )?;
        let mut planner = Planner::new(&db)?;
        assert_eq!(planner.next("hall", jan_1)?, at("2027-01-01T13:00:00Z")?);
        assert_eq!(planner.next("kitchen", jan_1)?, at("2027-01-01T10:00:00Z")?);
        planner.ensure_plans(jan_1)?;
        assert_eq!(saved_pick(&db, "hall")?.photo_id.as_deref(), Some("pip"));

        let state = catalog::library(&db, 0)?;
        assert_eq!(
            mutate(
                &db,
                &json!({"op":"rule_order", "previous":[2,3,1], "ids":[1,2,3]})
            ),
            Err(catalog::RULE_CHANGED.into())
        );
        for ids in [
            json!([3, 1, 1]),
            json!([3, 1]),
            json!([3, 1, 4]),
            json!([3, 1, "2"]),
        ] {
            let input = json!({"op":"rule_order", "previous":[3,1,2], "ids":ids});
            assert!(matches!(mutate(&db, &input), Err(error) if error != catalog::RULE_CHANGED));
        }
        assert_eq!(catalog::library(&db, 0)?, state);
        assert_eq!(saved_pick(&db, "hall")?.photo_id.as_deref(), Some("pip"));
        Ok(())
    }

    #[test]
    fn recurring_dates_follow_the_calendar_each_year() -> TestResult {
        let anchor = |kind, start, day| -> Result<_> {
            Ok(RuleDates::parse(kind, start, None)?.anchor(Date::strptime("%F", day)?))
        };
        for (kind, day) in [
            ("easter", "2026-04-05"),
            ("easter", "2027-03-28"),
            ("carnival", "2026-02-17"),
            ("first_sunday_of_may", "2022-05-01"),
            ("first_sunday_of_may", "2023-05-07"),
            ("first_sunday_of_may", "2026-05-03"),
        ] {
            assert!(anchor(kind, None, day)?.is_some());
        }
        assert!(anchor("first_sunday_of_may", None, "2026-05-10")?.is_none());
        assert!(anchor("first_sunday_of_may", None, "2027-05-03")?.is_none());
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
    fn hourly_rules_span_midnight_and_end_with_the_local_date_range() -> TestResult {
        let db = catalog()?;
        frame(&db, "hall")?;
        mutate(
            &db,
            &json!({"op":"rule_save", "title":"Holidays", "kind":"annual",
            "start":"12-31", "end":"01-01", "frame_ids":["hall"], "names":[], "themes":[],
            "cadence":5, "cadence_unit":"hours", "times":["21:15"]}),
        )?;
        let mut planner = Planner::new(&db)?;
        let before = at("2026-12-30T23:00:00Z")?;
        assert_eq!(
            planner.next("kitchen", before)?,
            at("2026-12-31T04:00:00Z")?
        );
        assert_eq!(planner.next("hall", before)?, at("2026-12-31T21:15:00Z")?);
        assert_eq!(
            planner.next("hall", at("2026-12-31T21:19:00Z")?)?,
            at("2027-01-01T02:15:00Z")?
        );
        assert_eq!(
            planner.next("hall", at("2027-01-01T22:15:00Z")?)?,
            at("2027-01-02T04:00:00Z")?
        );
        Ok(())
    }

    #[test]
    fn hourly_household_keeps_phase_through_edits_and_filter_only_dates() -> TestResult {
        let db = catalog()?;
        let schedule = json!({"op":"settings", "timezone":"Europe/Lisbon", "cadence":5,
            "cadence_unit":"hours", "times":["06:30"]});
        mutate(&db, &schedule)?;
        db.execute_batch(
            "UPDATE config SET hourly_anchor='2026-06-23';
            INSERT INTO rules (title,kind,start,frame_ids,names,themes,priority)
            VALUES ('Birthday','annual','06-24','[]','[]','[]',1);",
        )?;
        mutate(&db, &schedule)?;
        let after = at("2026-06-23T23:00:00Z")?;
        assert_eq!(
            Planner::new(&db)?.next("hall", after)?,
            at("2026-06-24T01:30:00Z")?
        );
        db.execute("UPDATE rules SET times='[\"09:00\",\"19:00\"]'", [])?;
        assert_eq!(Planner::new(&db)?.next("hall", after)?, at(SLOT)?);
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
    fn named_theme_rule_rejects_unsupported_suggestions_and_respects_overrides() -> TestResult {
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
             UPDATE regions SET suggested_name='Ana' WHERE photo_id='suggestion';
             INSERT INTO theme_scores (photo_id,theme_id,score) VALUES
                ('valid',100,0.65),('weak',100,0.649),('rejected',100,0.99),('suggestion',100,0.9),
                ('excluded',100,0.9),('offline',100,0.9);
             INSERT INTO photo_themes VALUES ('rejected','beach DAYS',0);",
        )?;
        let slots = [("hall".to_owned(), at(SLOT)?)];
        let picked = plan(&db, &slots)?;
        assert_eq!(picked["hall"].photo_id.as_deref(), Some("valid"));
        assert_eq!(
            picked["hall"].reason,
            "Ana by the sea: Only this photo matches Ana and “Beach days”."
        );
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
        assert!(manual["hall"].reason.contains("Ana and “Seaside”"));
        Ok(())
    }

    #[test]
    fn calendar_uses_live_suggestions_without_promoting_them_to_examples() -> TestResult {
        let mut db = Connection::open_in_memory()?;
        crate::engine::init_catalog(&mut db)?;
        photo(&db, "first", None, &[], Some("Ana"))?;
        photo(&db, "second", None, &[], Some("ANA"))?;
        photo(&db, "beach", None, &[], None)?;
        photo(&db, "other", None, &[], None)?;
        db.execute_batch(
            "UPDATE regions SET model='yunet:test',embedding=x'01';
             UPDATE regions SET suggested_name='ana' WHERE photo_id IN ('beach','other');
             INSERT INTO photo_themes VALUES ('beach','Sea',1);
             INSERT INTO rules (title,kind,start,frame_ids,names,themes,priority)
                VALUES ('By the sea','annual','06-24','[]','[\"Ana\"]','[\"Sea\"]',1);",
        )?;
        let slots = [("hall".into(), at(SLOT)?)];
        let picked = plan(&db, &slots)?;
        assert_eq!(picked["hall"].photo_id.as_deref(), Some("beach"));
        assert!(picked["hall"].reason.contains("Ana (suggested)"));
        let group = catalog::subjects::detail(&db, "r-first")?;
        assert_eq!(group["members"].as_array().map(Vec::len), Some(2));
        assert_eq!(group["suggestions"].as_array().map(Vec::len), Some(2));

        // The worker can withdraw a suggestion or invalidate one of its examples.
        // Reopen the cached preview without clearing plans in the test helper.
        for change in [
            "UPDATE regions SET suggested_name=NULL WHERE photo_id='beach'",
            "UPDATE regions SET model='yunet:other' WHERE photo_id='first'",
            "UPDATE regions SET embedding=NULL WHERE photo_id='first'",
            "UPDATE regions SET embedding=NULL WHERE photo_id='beach'",
        ] {
            let tx = db.unchecked_transaction()?;
            tx.execute(change, [])?;
            Planner::new(&tx)?.ensure_plans(Timestamp::MIN)?;
            assert!(saved_pick(&tx, "hall")?.photo_id.is_none(), "{change}");
        }

        // A second suggestion cannot replace a missing example, and new
        // conflicts apply even before the next worker pass.
        for change in [
            "DELETE FROM labels WHERE region_id='r-second'",
            "UPDATE photos SET excluded=1 WHERE id='first'",
            "UPDATE photos SET available=0 WHERE id='first'",
            "UPDATE regions SET photo_id='beach' WHERE photo_id='other'",
            "INSERT INTO labels VALUES ('r-beach','Pip')",
            "INSERT INTO rejections VALUES ('r-beach','ANA')",
            "INSERT INTO subject_separations VALUES ('r-beach','split',0),('r-first','split',1)",
            "UPDATE regions SET model='yolox22-person:v3'",
        ] {
            let tx = db.unchecked_transaction()?;
            tx.execute(change, [])?;
            assert!(plan(&tx, &slots)?["hall"].photo_id.is_none(), "{change}");
        }
        Ok(())
    }

    #[test]
    fn suggested_leads_count_for_variety_in_plans_and_past_offers() -> TestResult {
        let db = catalog()?;
        photo(&db, "lead", None, &[], None)?;
        photo(&db, "ana-1", None, &[], Some("Ana"))?;
        photo(&db, "ana-2", None, &[], Some("Ana"))?;
        photo(&db, "pip", None, &[], Some("Pip"))?;
        db.execute_batch(
            "UPDATE regions SET embedding=x'01';
             UPDATE regions SET w=.8,h=.8,suggested_name='ANA' WHERE photo_id='lead';",
        )?;
        let slots = [("left".into(), at(SLOT)?), ("right".into(), at(SLOT)?)];
        let simultaneous = plan(&db, &slots)?;
        assert_eq!(simultaneous["left"].photo_id.as_deref(), Some("lead"));
        assert_eq!(simultaneous["right"].photo_id.as_deref(), Some("pip"));

        delivery(&db, "left", "lead", "2026-06-23T08:00:00Z", None)?;
        let next = plan(&db, &slots)?;
        assert_eq!(next["left"].photo_id.as_deref(), Some("pip"));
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
        assert!(batch["hall"].reason.contains("tied"));
        db.execute("UPDATE photos SET excluded=1 WHERE id='third'", [])?;
        let simultaneous = plan(
            &db,
            &[("kitchen".into(), morning), ("hall".into(), morning)],
        )?;
        assert_eq!(simultaneous["hall"].photo_id.as_deref(), Some("first"));
        assert_eq!(
            simultaneous["kitchen"].reason,
            "The next-best photo was already picked for another frame."
        );
        db.execute(
            "UPDATE plans SET photo_id='first' WHERE frame_id='kitchen' AND slot=?1",
            [SLOT],
        )?;
        let missing = plan(&db, &[("hall".into(), afternoon)])?;
        assert_eq!(missing["hall"].photo_id.as_deref(), Some("second"));
        assert_eq!(missing["hall"].reason, simultaneous["kitchen"].reason);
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
    fn simultaneous_picks_prefer_clear_named_leads_to_unidentified_bodies() -> TestResult {
        let db = catalog()?;
        photo(
            &db,
            "ana",
            Some("2025-06-24"),
            &[1.0, 0.0, 0.0],
            Some("Ana"),
        )?;
        photo(
            &db,
            "pip",
            Some("2025-06-24"),
            &[0.0, 1.0, 0.0],
            Some("Pip"),
        )?;
        photo(
            &db,
            "mixed",
            Some("2005-06-24"),
            &[0.0, 0.0, 1.0],
            Some("Rui"),
        )?;
        // The portrait crop keeps 30% of the wide source: 18.4% face and 54.4% body on screen.
        db.execute_batch(
            "UPDATE regions SET w=0.8,h=0.8 WHERE photo_id='ana';
             UPDATE regions SET w=0.45,h=0.4 WHERE photo_id='pip';
             UPDATE photos SET width=1600 WHERE id='mixed';
             UPDATE regions SET model='yunet',x=0.49,w=0.12,h=0.46 WHERE photo_id='mixed';
             INSERT INTO regions (id,photo_id,kind,x,y,w,h,suggested_name)
             VALUES ('unidentified','mixed','person',0.58,0.1,0.204,0.8,'Ana');",
        )?;
        let slots = [("left".into(), at(SLOT)?), ("right".into(), at(SLOT)?)];
        let picks = plan(&db, &slots)?;
        assert_eq!(picks["left"].photo_id.as_deref(), Some("ana"));
        assert_eq!(picks["right"].photo_id.as_deref(), Some("pip"));

        db.execute("UPDATE photos SET excluded=1 WHERE id='pip'", [])?;
        let fallback = plan(&db, &slots)?;
        assert_eq!(fallback["right"].photo_id.as_deref(), Some("mixed"));
        Ok(())
    }

    #[test]
    fn a_tiny_new_companion_does_not_hide_a_repeated_lead_on_another_frame() -> TestResult {
        let db = catalog()?;
        photo(&db, "ana", Some("2025-06-24"), &[1.0, 0.0], Some("Ana"))?;
        photo(&db, "pip", Some("2025-06-24"), &[0.90, 0.436], Some("Pip"))?;
        photo(
            &db,
            "burst",
            Some("2025-06-24"),
            &[0.94, 0.341],
            Some("Rui"),
        )?;
        photo(&db, "repeat", Some("2005-06-24"), &[0.0, 1.0], Some("aNA"))?;
        db.execute_batch(
            "UPDATE regions SET w=0.9,h=0.9 WHERE photo_id='ana';
             UPDATE regions SET w=0.8,h=0.8 WHERE photo_id='repeat';
             INSERT INTO regions (id,photo_id,kind,x,y,w,h)
             VALUES ('companion','repeat','person',0.9,0.9,0.06,0.06);
             INSERT INTO labels VALUES ('companion','Pip');",
        )?;
        let picks = plan(
            &db,
            &[("left".into(), at(SLOT)?), ("right".into(), at(SLOT)?)],
        )?;
        assert_eq!(picks["left"].photo_id.as_deref(), Some("ana"));
        assert_eq!(picks["right"].photo_id.as_deref(), Some("pip"));
        Ok(())
    }

    #[test]
    fn planned_subjects_count_only_where_and_how_prominently_they_are_shown() -> TestResult {
        let mut db = Connection::open_in_memory()?;
        crate::engine::init_catalog(&mut db)?;
        frame(&db, "left")?;
        for (id, name) in [
            ("group", "Ana"),
            ("pip", "Pip"),
            ("rui", "Rui"),
            ("vera", "Vera"),
        ] {
            photo(&db, id, None, &[], Some(name))?;
        }
        db.execute_batch(
            "UPDATE photos SET width=1600 WHERE id='group';
             UPDATE regions SET model='yunet',x=0.15,w=0.22,h=0.8 WHERE photo_id='group';
             UPDATE regions SET w=0.5,h=0.5 WHERE photo_id='pip';
             UPDATE regions SET w=0.55,h=0.4 WHERE photo_id='rui';
             UPDATE regions SET w=0.5,h=0.4 WHERE photo_id='vera';
             INSERT INTO regions (id,photo_id,kind,x,y,w,h,model) VALUES
                ('offside','group','person',0.65,0.25,0.18,0.5,'yunet'),
                ('companion','group','person',0.35,0.92,0.02,0.04,'manual');
             INSERT INTO labels VALUES ('offside','Pip'),('companion','Rui');
             INSERT INTO rules (title,kind,start,frame_ids,names,themes,priority)
                VALUES ('Group photo','once','2026-06-24','[\"left\"]','[\"Ana\"]','[]',1);",
        )?;
        let slots = [("left".into(), at(SLOT)?), ("right".into(), at(SLOT)?)];
        let portrait = plan(&db, &slots)?;
        assert_eq!(portrait["left"].photo_id.as_deref(), Some("group"));
        assert_eq!(portrait["right"].photo_id.as_deref(), Some("pip"));
        let cached = plan(&db, &slots[1..])?;
        assert_eq!(cached["right"].photo_id.as_deref(), Some("pip"));

        // Rotating the left frame brings Pip into view, changing the right frame's pick.
        mutate(
            &db,
            &json!({"op":"frame_update", "id":"left", "name":"Left", "orientation":"landscape"}),
        )?;
        Planner::new(&db)?.ensure_plans(Timestamp::MIN)?;
        assert_eq!(saved_pick(&db, "left")?.photo_id.as_deref(), Some("group"));
        assert_eq!(saved_pick(&db, "right")?.photo_id.as_deref(), Some("rui"));

        // Pip is still a valid match for a calendar rule even when cropped out.
        db.execute_batch(
            "UPDATE frames SET orientation='portrait' WHERE id='left';
             UPDATE rules SET names='[\"Pip\"]';
             UPDATE photos SET excluded=1 WHERE id='pip';",
        )?;
        let named = plan(&db, &slots)?;
        assert_eq!(named["left"].photo_id.as_deref(), Some("group"));
        assert_eq!(
            named["left"].reason,
            "Group photo: Only this photo matches Pip."
        );
        Ok(())
    }

    #[test]
    fn explanation_credits_the_advantage_over_the_closest_photo() -> TestResult {
        let db = catalog()?;
        frame(&db, "hall")?;
        photo(&db, "previous", Some("2025-01-03"), &[], None)?;
        delivery(&db, "hall", "previous", "2026-06-23T08:00:00Z", Some(true))?;
        for id in ["a", "b", "c"] {
            photo(&db, id, Some("2026-06-24"), &[], Some("Ana"))?;
        }
        // All three bring the same year and favorite. Only A and C include Pip,
        // and C is the closer alternative even though B comes first by ID.
        db.execute_batch(
            "INSERT INTO regions (id,photo_id,kind,x,y,w,h) VALUES
                ('pip-a','a','cat',.6,.1,.3,.3),('pip-c','c','cat',.6,.1,.1,.1);
             INSERT INTO labels VALUES ('pip-a','Pip'),('pip-c','Pip');
             INSERT INTO subject_preferences VALUES ('person','Ana','favorite'),('cat','Pip','more_often');",
        )?;
        let slots = [("hall".into(), at(SLOT)?)];
        let picks = plan(&db, &slots)?;
        assert_eq!(picks["hall"].photo_id.as_deref(), Some("a"));
        assert_eq!(
            picks["hall"].reason,
            "Your “More often” setting for Pip counted more in this crop."
        );
        Ok(())
    }

    #[test]
    fn a_repeated_preferred_companion_does_not_tip_a_close_pick() -> TestResult {
        let db = catalog()?;
        frame(&db, "hall")?;
        photo(&db, "group", None, &[], Some("Ana"))?;
        photo(&db, "portrait", None, &[], Some("Ana"))?;
        photo(&db, "previous", None, &[], Some("Pip"))?;
        db.execute_batch(
            "UPDATE photos SET excluded=1 WHERE id='previous';
             UPDATE regions SET w=.5,h=.5 WHERE photo_id='group';
             UPDATE regions SET w=.54,h=.54 WHERE photo_id='portrait';
             INSERT INTO regions (id,photo_id,kind,x,y,w,h)
                VALUES ('companion','group','person',.7,.1,.2,.2);
             INSERT INTO labels VALUES ('companion','Pip');
             INSERT INTO subject_preferences VALUES ('person','Pip','more_often');",
        )?;
        let slots = [("hall".into(), at(SLOT)?)];
        let fresh = plan(&db, &slots)?;
        assert_eq!(fresh["hall"].photo_id.as_deref(), Some("group"));
        assert!(
            fresh["hall"]
                .reason
                .contains("“More often” setting for Pip")
        );

        delivery(&db, "hall", "previous", "2026-06-17T08:00:00Z", None)?;
        assert_eq!(
            plan(&db, &slots)?["hall"].photo_id.as_deref(),
            Some("portrait")
        );

        // The extra weight comes back as the offer moves down the history window.
        photo(&db, "filler", None, &[], None)?;
        db.execute("UPDATE photos SET excluded=1 WHERE id='filler'", [])?;
        for day in 18..=23 {
            delivery(
                &db,
                "hall",
                "filler",
                &format!("2026-06-{day}T08:00:00Z"),
                None,
            )?;
        }
        assert_eq!(
            plan(&db, &slots)?["hall"].photo_id.as_deref(),
            Some("group")
        );
        Ok(())
    }

    #[test]
    fn preferences_count_each_visible_subject_once_and_cap_group_photos() -> TestResult {
        let db = catalog()?;
        photo(&db, "group", None, &[], Some("Ana"))?;
        db.execute_batch(
            "INSERT INTO regions (id,photo_id,kind,x,y,w,h) VALUES
                ('reflection','group','person',0.6,0.1,0.3,0.3),
                ('cat','group','cat',0.1,0.7,0.2,0.2);
             INSERT INTO labels VALUES ('reflection','ANA'),('cat','Pip');
             INSERT INTO subject_preferences VALUES ('person','ana','more_often'),('cat','Pip','favorite');",
        )?;
        let panel = Panel {
            size: (480, 800),
            orientation: "portrait".into(),
        };
        let bonus = || -> rusqlite::Result<f64> {
            Ok(load_photos(&db)?["group"]
                .visible_subjects(&panel)
                .preference_bonus(|_| 0.0))
        };
        // The cat covers a quarter of the lead's area, so both contribute equally.
        assert!((bonus()? - 0.72).abs() < 1e-9);
        db.execute("UPDATE regions SET w=.4,h=.4,y=.5 WHERE id='cat'", [])?;
        assert!((bonus()? - 0.9).abs() < 1e-9);
        db.execute_batch(
            "UPDATE photos SET width=2400;
             UPDATE regions SET x=.05,w=.1 WHERE kind='person';
             UPDATE regions SET x=.85,w=.05,h=.05 WHERE kind='cat';
             DELETE FROM subject_preferences WHERE kind='person';",
        )?;
        assert_eq!(bonus()?, 0.0);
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
    fn history_breaks_timestamp_ties_and_keeps_older_confirmations() -> TestResult {
        let db = catalog()?;
        frame(&db, "hall")?;
        for id in ["confirmed", "recent", "latest"] {
            photo(&db, id, None, &[], None)?;
        }
        delivery(&db, "hall", "confirmed", "2026-06-01T08:00:00Z", Some(true))?;
        for day in 2..=13 {
            let id = if day == 13 { "latest" } else { "recent" };
            let slot = format!("2026-06-{day:02}T08:00:00Z");
            delivery(&db, "hall", id, &slot, None)?;
        }
        db.execute(
            "UPDATE deliveries SET offered_at=?1 WHERE slot=?2",
            ["2026-06-12T08:00:00Z", "2026-06-13T08:00:00Z"],
        )?;
        let history = load_history(&db)?;
        let hall = &history["hall"];
        assert_eq!(hall.recent[0], "latest");
        assert_eq!(hall.recent[1..], ["recent"; 11]);
        assert_eq!(hall.confirmed.as_deref(), Some("confirmed"));
        Ok(())
    }

    #[test]
    fn rotation_reaches_photos_beyond_the_recent_window() -> TestResult {
        for named_portraits in [false, true] {
            let db = catalog()?;
            for n in 0..16 {
                let id = format!("photo-{n}");
                let name = (named_portraits && n < 15).then_some(id.as_str());
                photo(&db, &id, None, &[], name)?;
            }
            if named_portraits {
                db.execute_batch(
                    "UPDATE regions SET x=0,y=0,w=1,h=1 WHERE photo_id<>'photo-15';
                     DELETE FROM regions WHERE photo_id='photo-15';",
                )?;
            }
            let mut seen = std::collections::BTreeSet::new();
            for day in 1..=16 {
                let slot = format!("2026-06-{day:02}T08:00:00Z");
                let picks = plan(&db, &[("hall".into(), at(&slot)?)])?;
                let id = picks["hall"].photo_id.as_deref().ok_or("no pick")?;
                assert!(
                    seen.insert(id.to_owned()),
                    "repeated {id} on day {day} with named portraits: {named_portraits}"
                );
                delivery(&db, "hall", id, &slot, Some(true))?;
            }
        }
        Ok(())
    }

    #[test]
    fn a_near_duplicate_can_return_near_the_end_of_the_recent_window() -> TestResult {
        let db = catalog()?;
        frame(&db, "hall")?;
        photo(&db, "first", None, &[1.0, 0.0], None)?;
        photo(&db, "burst", None, &[1.0, 0.0], Some("Ana"))?;
        db.execute(
            "INSERT INTO subject_preferences VALUES ('person','Ana','favorite')",
            [],
        )?;
        photo(&db, "other", None, &[], None)?;
        delivery(&db, "hall", "first", "2026-06-01T08:00:00Z", Some(true))?;
        let slots = [("hall".into(), at(SLOT)?)];
        let recent = plan(&db, &slots)?;
        assert_eq!(recent["hall"].photo_id.as_deref(), Some("other"));
        assert!(recent["hall"].reason.contains("very similar"));

        for day in 2..=12 {
            let id = format!("later-{day}");
            photo(&db, &id, None, &[], None)?;
            let slot = format!("2026-06-{day:02}T08:00:00Z");
            delivery(&db, "hall", &id, &slot, Some(true))?;
        }
        let older = plan(&db, &slots)?;
        assert_eq!(older["hall"].photo_id.as_deref(), Some("burst"));
        assert!(older["hall"].reason.contains("“Favorite” setting for Ana"));
        Ok(())
    }

    #[test]
    fn favorites_can_return_late_in_the_household_rotation_but_not_early() -> TestResult {
        let db = catalog()?;
        frame(&db, "kitchen")?;
        photo(&db, "ana", None, &[], Some("Ana"))?;
        photo(&db, "favorite", None, &[], Some("Pip"))?;
        for id in ["1", "2", "3", "4", "5", "6", "excluded"] {
            photo(&db, id, None, &[], None)?;
        }
        db.execute_batch(
            "INSERT INTO plans(frame_id,slot,local_day,reason)
                SELECT id,next_wake,'2026-06-24','Hold' FROM frames WHERE id='kitchen';
             UPDATE photos SET excluded=1 WHERE id='excluded';
             INSERT INTO rules (title,kind,start,frame_ids,names,themes,priority)
                VALUES ('Birthday','annual','06-24','[]','[\"Ana\",\"Pip\"]','[]',1);",
        )?;
        let pick = || -> Result<Option<String>> {
            Ok(plan(&db, &[("hall".into(), at(SLOT)?)])?["hall"]
                .photo_id
                .clone())
        };
        assert_eq!(pick()?.as_deref(), Some("ana"));
        db.execute(
            "INSERT INTO subject_preferences VALUES ('person','Pip','favorite')",
            [],
        )?;
        assert_eq!(pick()?.as_deref(), Some("favorite"));
        delivery(&db, "kitchen", "favorite", "2026-06-01T08:00:00Z", None)?;
        for day in 2..=6 {
            let slot = format!("2026-06-{day:02}T08:00:00Z");
            delivery(&db, "kitchen", &day.to_string(), &slot, Some(true))?;
            // With eight eligible photos, Pip's advantage overcomes one offer
            // at position six. Neither the two-photo shortlist nor failures set the pace.
            let expected = if day == 6 { "favorite" } else { "ana" };
            assert_eq!(pick()?.as_deref(), Some(expected), "position {day}");
        }
        delivery(
            &db,
            "kitchen",
            "favorite",
            "2026-06-07T08:00:00Z",
            Some(false),
        )?;
        assert_eq!(pick()?.as_deref(), Some("favorite"));
        db.execute("UPDATE deliveries SET confirmed=1 WHERE confirmed=0", [])?;
        assert_eq!(pick()?.as_deref(), Some("ana"));
        Ok(())
    }

    #[test]
    fn rotation_counts_offers_across_frames_even_on_special_dates() -> TestResult {
        let db = catalog()?;
        frame(&db, "kitchen")?;
        for id in ["a", "b"] {
            photo(&db, id, None, &[], Some("Ana"))?;
        }
        photo(&db, "other", None, &[], None)?;
        photo(&db, "latest", None, &[], None)?;
        db.execute(
            "INSERT INTO rules (title,kind,start,frame_ids,names,themes,priority)
             VALUES ('Birthday','annual','06-24','[]','[\"Ana\"]','[]',1)",
            [],
        )?;
        // The last four nonfailed offers include A twice and B once. Neither is
        // the kitchen's latest offer or confirmation.
        for (day, id, confirmed) in [
            (1, "b", Some(true)),
            (2, "a", Some(true)),
            (3, "b", Some(true)),
            (4, "a", None),
            (5, "b", Some(false)),
            (6, "latest", Some(true)),
        ] {
            let slot = format!("2026-06-{day:02}T08:00:00Z");
            delivery(&db, "kitchen", id, &slot, confirmed)?;
        }
        let picks = plan(&db, &[("hall".into(), at(SLOT)?)])?;
        assert_eq!(picks["hall"].photo_id.as_deref(), Some("b"));
        assert!(picks["hall"].reason.contains("more often this rotation"));
        assert!(picks["hall"].reason.contains("offered before"));
        Ok(())
    }

    #[test]
    fn a_long_special_date_keeps_alternating_its_two_photos() -> TestResult {
        let db = catalog()?;
        frame(&db, "hall")?;
        for id in ["a", "b"] {
            photo(&db, id, None, &[], Some("Ana"))?;
        }
        for n in 0..14 {
            photo(&db, &format!("other-{n}"), None, &[], None)?;
        }
        db.execute(
            "INSERT INTO rules (title,kind,start,end,frame_ids,names,themes,priority)
             VALUES ('Holiday','annual','06-01','06-30','[]','[\"Ana\"]','[]',1)",
            [],
        )?;
        // Keep going after both photos have filled the entire household window.
        for day in 1..=18 {
            let slot = format!("2026-06-{day:02}T08:00:00Z");
            let picks = plan(&db, &[("hall".into(), at(&slot)?)])?;
            let id = picks["hall"].photo_id.as_deref().ok_or("no pick")?;
            assert_eq!(id, if day % 2 == 0 { "b" } else { "a" });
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
        assert_eq!(
            reason,
            "Beach weekend: A photo from 2012 adds more variety than one from 2025."
        );
        for id in ["a-last", "d-different-year"] {
            let tx = db.unchecked_transaction()?;
            tx.execute(
                "UPDATE photos SET date_source='filename_day' WHERE id=?",
                [id],
            )?;
            let weak = plan(&tx, &slots)?;
            assert_eq!(weak["hall"].photo_id.as_deref(), Some("c-different-scene"));
        }
        db.execute(
            "UPDATE photos SET excluded=1 WHERE id='d-different-year'",
            [],
        )?;
        let scene = plan(&db, &slots)?;
        assert_eq!(scene["hall"].photo_id.as_deref(), Some("c-different-scene"));
        assert_eq!(
            scene["hall"].reason,
            "Beach weekend: A bigger change of scene from this frame’s last pick."
        );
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
        assert!(birthday["hall"].reason.contains("Ana again"));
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
        assert!(
            companion["hall"]
                .reason
                .contains("Pip wasn’t in this frame’s last pick")
        );
        Ok(())
    }

    #[test]
    fn occasion_uses_manual_dates_before_camera_dates_or_filename_estimates() -> TestResult {
        let mut db = Connection::open_in_memory()?;
        crate::engine::init_catalog(&mut db)?;
        photo(&db, "a", Some("2025-01-03"), &[], Some("Ana"))?;
        photo(
            &db,
            "b",
            Some("2012-06-24T23:59:00-03:00"),
            &[],
            Some("Ana"),
        )?;
        db.execute_batch(
            "INSERT INTO rules (title,kind,start,frame_ids,names,themes,priority)
              VALUES ('Birthday','annual','06-24','[]','[\"Ana\"]','[]',1);
             UPDATE photos SET date_source='filename_day' WHERE id='b';",
        )?;
        frame(&db, "hall")?;
        let preview = || -> Result<Pick> {
            Planner::new(&db)?.ensure_plans(Timestamp::MIN)?;
            Ok(saved_pick(&db, "hall")?)
        };
        assert_eq!(preview()?.photo_id.as_deref(), Some("a"));
        for source in ["camera", "filename"] {
            db.execute("UPDATE photos SET date_source=? WHERE id='b'", [source])?;
            let pick = preview()?;
            assert_eq!(pick.photo_id.as_deref(), Some("b"));
            let reason = &pick.reason;
            assert!(reason.contains("June 24, 2012, on the same calendar day"));
            assert_eq!(reason.contains("filename"), source == "filename");
            assert_eq!(reason.contains("Taken"), source == "camera");
        }
        let correct = |day: &str| -> Result<Pick> {
            let prior = catalog::photo(&db, "b")?;
            mutate(
                &db,
                &json!({"op":"photo_date","photo_id":"b","date":day,
                    "previous":prior["captured_at"],"previous_source":prior["date_source"]}),
            )?;
            preview()
        };
        assert_eq!(correct("2026-02-01")?.photo_id.as_deref(), Some("a"));
        let manual = correct("2026-06-24")?;
        assert_eq!(manual.photo_id.as_deref(), Some("b"));
        assert!(manual.reason.contains("Taken June 24, 2026"));
        assert!(!manual.reason.contains("filename"));
        let group = catalog::subjects::detail(&db, "r-b")?;
        assert_eq!(group["members"][0]["captured_at"], "2026-06-24");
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
        assert!(reason.starts_with("Ana birthday: Taken June 25, 2012"));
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
        db.execute_batch(crate::catalog::SCHEMA)?;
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
            "INSERT INTO regions (id,photo_id,kind,x,y,w,h)
             VALUES ('r-' || ?1,?1,'person',0.1,0.1,0.4,0.4)",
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
