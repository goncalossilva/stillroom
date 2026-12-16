use rusqlite::Connection;

use super::{MEMBERS, rows};
use crate::selection::embedding;

// The manual picker uses the worker's SFace vectors but has its own review thresholds.
type Face = [f32; 128];
const REVIEW_FLOOR: f32 = 0.56;
const NAME_FLOOR: f32 = 0.60;
const NAME_MARGIN: f32 = 0.08;

struct Portrait {
    key: String,
    photo: String,
    named: bool,
    blocked: bool,
    face: Option<Face>,
}

pub(super) fn likely(c: &Connection, key: &str) -> Result<Vec<String>, String> {
    let portraits = portraits(c, key)?;
    let mut groups = portraits.chunk_by(|a, b| a.key == b.key);
    let Some(query) = groups.next().filter(|g| g[0].key == key).and_then(center) else {
        return Ok(Vec::new());
    };

    let mut matches = Vec::new();
    let mut names = Vec::new();
    for group in groups {
        let target = &group[0];
        if target.named {
            names.push(group);
        } else if !target.blocked
            && let Some(other) = center(group)
        {
            let score = dot(&query, &other);
            if score >= REVIEW_FLOOR {
                matches.push((score, target.key.as_str()));
            }
        }
    }
    if let Some((score, name)) = likely_name(&query, names) {
        matches.push((score, name));
    }
    matches.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    Ok(matches
        .into_iter()
        .take(3)
        .map(|(_, key)| key.to_owned())
        .collect())
}

fn likely_name<'a>(query: &Face, groups: Vec<&'a [Portrait]>) -> Option<(f32, &'a str)> {
    let mut names = Vec::new();
    for group in groups {
        let mut scores: Vec<_> = group
            .chunk_by(|a, b| a.photo == b.photo)
            .filter_map(|photo| {
                photo
                    .iter()
                    .filter_map(|p| p.face.as_ref().map(|f| dot(query, f)))
                    .max_by(f32::total_cmp)
            })
            .collect();
        scores.sort_unstable_by(|a, b| b.total_cmp(a));
        if let Some(&best) = scores.first() {
            names.push((best, scores.get(1).copied(), &group[0]));
        }
    }
    // Even one close example of a rival name vetoes a guess. A blocked winner
    // must not promote the runner-up. Never count suggestions as confirmations.
    names.sort_by(|a, b| b.0.total_cmp(&a.0));
    let (best, Some(second), target) = *names.first()? else {
        return None;
    };
    // For intentional review, judge the two photos together, but require both
    // to clear the merge floor and the weaker one to beat every competing name.
    let score = (best + second) / 2.0;
    (!target.blocked
        && score >= NAME_FLOOR
        && second >= REVIEW_FLOOR
        && names
            .get(1)
            .is_none_or(|runner| second - runner.0 >= NAME_MARGIN))
    .then_some((score, target.key.as_str()))
}

fn portraits(c: &Connection, key: &str) -> Result<Vec<Portrait>, String> {
    // Check conflicts across whole subjects, including drawn boxes and pending
    // suggestions. Only fetch vectors for actual members, in subject/photo order.
    let sql = format!("{MEMBERS}, people AS MATERIALIZED (
        SELECT id,photo_id,subject,label,suggestion,excluded,cluster_id,recognition_model
        FROM members WHERE kind='person'
    ), source AS (
        SELECT id,photo_id FROM people WHERE subject=?1
    ), blocked AS (
        SELECT subject FROM people WHERE photo_id IN (SELECT photo_id FROM source)
           OR label COLLATE NOCASE IN (SELECT name FROM rejections WHERE region_id IN (SELECT id FROM source))
           OR id IN (SELECT b.region_id FROM subject_separations a
                     JOIN subject_separations b ON a.decision=b.decision AND a.side<>b.side
                     WHERE a.region_id IN (SELECT id FROM source))
    )
    SELECT m.subject,m.photo_id,m.label IS NOT NULL,m.subject IN blocked,
           CASE WHEN NOT m.excluded AND m.recognition_model='yunet23-sface21:v1'
                  AND (m.label IS NOT NULL OR m.cluster_id IS NULL OR m.cluster_id GLOB 'auto:*'
                       OR m.cluster_id GLOB 'manual:merge:*' OR m.cluster_id GLOB 'manual:split:*')
                THEN r.embedding END
    FROM people m JOIN regions r ON r.id=m.id
    WHERE m.suggestion IS NULL ORDER BY m.subject=?1 DESC,m.subject,m.photo_id,m.id");
    rows(c, &sql, [key], |row| {
        let face = row
            .get_ref(4)?
            .as_blob()
            .ok()
            .and_then(|bytes| embedding(bytes).try_into().ok())
            .and_then(normalize);
        Ok(Portrait {
            key: row.get(0)?,
            photo: row.get(1)?,
            named: row.get(2)?,
            blocked: row.get(3)?,
            face,
        })
    })
}

// A merge acts on the entire unnamed group. Don't recommend a partial match.
fn center(group: &[Portrait]) -> Option<Face> {
    let mut sum = [0.0; 128];
    for portrait in group {
        for (total, value) in sum.iter_mut().zip(portrait.face.as_ref()?) {
            *total += value;
        }
    }
    normalize(sum)
}

fn normalize(mut face: Face) -> Option<Face> {
    let norm = dot(&face, &face).sqrt();
    if norm <= 1e-8 {
        return None;
    }
    for value in &mut face {
        *value /= norm;
    }
    Some(face)
}

fn dot(a: &Face, b: &Face) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}
