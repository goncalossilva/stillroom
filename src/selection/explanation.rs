//! Explain a pick before the next frame changes the comparison set.
use super::{Candidate, Date, Match, Photo, Preference, References, Repeat, Rule};

pub(super) fn explain(
    best: &Candidate<'_>,
    second: Option<&Candidate<'_>>,
    references: &References<'_>,
    rule: Option<&Rule>,
    occasion: Option<Date>,
    fixed_name: Option<&str>,
) -> String {
    let mut reason = rule.map_or_else(String::new, |r| format!("{}: ", r.title));
    let why = match second {
        None => only_match(&best.matched),
        Some(next) if !best.beats(next) => {
            "The top photos tied, so Stillroom picked the first by photo ID.".into()
        }
        Some(next) => describe(best, next, references, occasion, fixed_name),
    };
    reason.push_str(&why);
    // A repeat is useful context, not necessarily why this photo won.
    if references.planned.photos.contains_key(best.id) {
        reason.push_str(" This photo is also planned for another frame.");
    } else if references.confirmed(best.id) {
        reason.push_str(" A frame previously confirmed displaying this photo.");
    } else if references.photos.contains_key(best.id) || best.photo.offers_this_rotation > 0 {
        reason.push_str(" This photo was offered before.");
    }
    reason
}

fn describe(
    best: &Candidate<'_>,
    next: &Candidate<'_>,
    references: &References<'_>,
    occasion: Option<Date>,
    fixed_name: Option<&str>,
) -> String {
    match strongest(best, next, occasion) {
        Advantage::Preference => preference(best, next, |name| {
            references.preference_exposure(name, fixed_name)
        }),
        Advantage::Prominence => prominent_subject(best),
        Advantage::Novelty(name) => {
            let who = best.photo.subject(name);
            match references.recent.len() {
                _ if next.matched.visible.names.contains_key(name) => {
                    format!("{who} stands out more in this crop.")
                }
                0 => format!("{who} stands out in this crop."),
                1 => format!("{who} wasn’t in this frame’s last pick."),
                n => format!("{who} wasn’t in this frame’s last {n} picks."),
            }
        }
        Advantage::Repetition(name) => {
            if best.matched.visible.names.contains_key(name) {
                format!(
                    "This crop puts less emphasis on {} than the next-best photo.",
                    best.photo.subject(name)
                )
            } else if references.planned.names.contains_key(name) {
                format!(
                    "The next-best photo would repeat {} from another frame’s pick.",
                    next.photo.subject(name)
                )
            } else {
                format!(
                    "The next-best photo would feature {} again.",
                    next.photo.subject(name)
                )
            }
        }
        Advantage::Theme(theme) => {
            format!("A stronger match for “{theme}” than the next-best photo.")
        }
        Advantage::Occasion(event, captured) => {
            let taken = best.photo.taken();
            let date = captured.strftime("%B %-d, %Y");
            if (captured.month(), captured.day()) == (event.month(), event.day()) {
                format!("{taken} {date}, on the same calendar day.")
            } else {
                format!(
                    "{taken} {date}, close to {} on the calendar.",
                    event.strftime("%B %-d")
                )
            }
        }
        Advantage::Year(date) => {
            let year = date.year();
            if let Some(other) = next
                .photo
                .captured
                .filter(|_| !next.photo.filename_date && !best.photo.filename_date)
            {
                format!(
                    "A photo from {year} adds more variety than one from {}.",
                    other.year()
                )
            } else {
                format!(
                    "{} in {year}, adding variety to the years in rotation.",
                    best.photo.taken()
                )
            }
        }
        Advantage::Scene => {
            if let Some(id) = next.score.closest_scene
                && best.photo.comparable_to(next.photo)
            {
                format!("A bigger change of scene from {}.", references.pick(id))
            } else {
                "A change of scene from the other picks.".into()
            }
        }
        Advantage::Repeat => avoid_repeat(best, next, references),
    }
}

enum Advantage<'a> {
    Preference,
    Prominence,
    Novelty(&'a str),
    Repetition(&'a str),
    Theme(&'a str),
    Occasion(Date, Date),
    Year(Date),
    Scene,
    Repeat,
}

// A big bonus shared by both photos explains nothing. Use the largest edge
// over the runner-up, counting subject novelty and repetition as one net term.
fn strongest<'a>(
    best: &Candidate<'a>,
    next: &Candidate<'a>,
    occasion: Option<Date>,
) -> Advantage<'a> {
    let (a, b) = (&best.score, &next.score);
    let mut edge = a.prominence - b.prominence;
    let mut why = Advantage::Prominence;
    let mut consider = |difference, reason| {
        if difference > edge {
            edge = difference;
            why = reason;
        }
    };
    consider(a.preference - b.preference, Advantage::Preference);
    consider(b.penalty - a.penalty, Advantage::Repeat);
    let novelty = a.novelty.weight - b.novelty.weight;
    let repetition = b.repetition.weight - a.repetition.weight;
    if novelty >= repetition {
        if let Some(name) = a.novelty.key {
            consider(novelty + repetition, Advantage::Novelty(name));
        }
    } else if let Some(name) = b.repetition.key {
        consider(novelty + repetition, Advantage::Repetition(name));
    }
    if let Some((theme, _)) = best.matched.theme {
        consider(a.theme - b.theme, Advantage::Theme(theme));
    }
    if let Some(date) = best.photo.captured {
        if let Some(event) = occasion {
            consider(a.proximity - b.proximity, Advantage::Occasion(event, date));
        }
        consider(a.year - b.year, Advantage::Year(date));
    }
    consider(a.scene - b.scene, Advantage::Scene);
    why
}

fn only_match(matched: &Match<'_>) -> String {
    let name = matched.name.map(|(name, tagged)| subject(name, tagged));
    match (name, matched.theme) {
        (Some(name), Some((theme, _))) => format!("Only this photo matches {name} and “{theme}”."),
        (Some(name), None) => format!("Only this photo matches {name}."),
        (None, Some((theme, _))) => format!("Only this photo matches “{theme}”."),
        (None, None) => "The only available photo.".into(),
    }
}

fn prominent_subject(best: &Candidate<'_>) -> String {
    let visible = &best.matched.visible;
    let who = if let Some((name, tagged)) = best.matched.name {
        subject(name, tagged)
    } else if let Some(name) = visible.lead().0 {
        best.photo.subject(name)
    } else if visible.main_is_cat {
        "A cat".into()
    } else {
        "A person".into()
    };
    format!("{who} stands out in this crop.")
}

fn preference(
    best: &Candidate<'_>,
    next: &Candidate<'_>,
    exposure: impl Fn(&str) -> f64,
) -> String {
    let (a, b) = (&best.matched.visible, &next.matched.visible);
    // Don't credit a favorite who contributed just as much to the other photo.
    let mut gains = a.preferred.iter().filter(|&(key, &entry)| {
        let exposure = exposure(key.0);
        let other = b
            .preferred
            .get(key)
            .map_or(0.0, |&e| b.preference_weight(e, exposure));
        a.preference_weight(entry, exposure) > other
    });
    match (gains.next(), gains.next(), gains.next()) {
        (Some((key, &(setting, _))), None, _) => {
            let setting = match setting {
                Preference::Favorite => "Favorite",
                Preference::MoreOften => "More often",
            };
            let who = best.photo.subject(key.0);
            if b.preferred.contains_key(key) {
                format!("Your “{setting}” setting for {who} counted more in this crop.")
            } else {
                format!("Your “{setting}” setting for {who} gave this photo an edge.")
            }
        }
        (Some((first, _)), Some((second, _)), None) if first.0 != second.0 => {
            format!(
                "Your preferences for {} and {} helped this photo.",
                best.photo.subject(first.0),
                best.photo.subject(second.0)
            )
        }
        _ => format!(
            "This crop includes {} subjects you chose to see more often.",
            a.preferred.len()
        ),
    }
}

fn avoid_repeat(best: &Candidate<'_>, next: &Candidate<'_>, references: &References<'_>) -> String {
    match next.score.repeat {
        Repeat::Exact if references.planned.photos.contains_key(next.id) => {
            "The next-best photo was already picked for another frame.".into()
        }
        Repeat::Exact => format!("The next-best photo was {}.", references.pick(next.id)),
        Repeat::Similar(id) => format!(
            "The next-best photo looks very similar to {}.",
            references.pick(id)
        ),
        Repeat::Rotation if best.photo.offers_this_rotation == 0 => {
            if let Some(position) = next.photo.last_offer {
                format!("The next-best photo came up {position} picks ago across all frames.")
            } else {
                "This photo hasn’t come up in the current rotation.".into()
            }
        }
        Repeat::Rotation if next.photo.offers_this_rotation > best.photo.offers_this_rotation => {
            "The next-best photo came up more often this rotation.".into()
        }
        Repeat::Rotation => "A preferred subject helped this photo return sooner.".into(),
    }
}

impl References<'_> {
    fn pick(&self, id: &str) -> String {
        if self.planned.photos.contains_key(id) {
            return "another frame’s upcoming pick".into();
        }
        match self.recent.iter().position(|photo| photo == id) {
            Some(0) => "this frame’s last pick".into(),
            Some(i) => format!("this frame’s pick {} turns ago", i + 1),
            None if self.confirmed(id) => "a frame’s last confirmed photo".into(),
            None => "another frame’s last pick".into(),
        }
    }

    fn confirmed(&self, id: &str) -> bool {
        self.history
            .values()
            .any(|h| h.confirmed.as_deref() == Some(id))
    }
}

impl Photo {
    fn subject(&self, name: &str) -> String {
        let identity = &self.names[name];
        subject(&identity.display, identity.tagged)
    }

    fn taken(&self) -> &'static str {
        if self.filename_date {
            "The filename suggests it was taken"
        } else {
            "Taken"
        }
    }
}

fn subject(name: &str, tagged: bool) -> String {
    if tagged {
        name.into()
    } else {
        format!("{name} (suggested)")
    }
}
