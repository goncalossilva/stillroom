use std::collections::{BTreeMap, HashSet};

use rusqlite::Connection;
use serde::Serialize;
use serde_json::{Value, json};

use super::{
    CHANGED, ID_LIMIT, MATCH_PAIR, MEMBERS, appearance, decide_unnamed, invalidate_matches, rows,
    selection, text,
};
use crate::engine::StoreResult;

const MAX_PAIRS: usize = 100;

// A conflict has to cross the two groups of one pair, not any two groups in
// the batch. Aggregate by photo or decision rather than joining member lists.
const CONFLICTS: &str = "
    SELECT review_pair FROM reviewed GROUP BY review_pair,photo_id
        HAVING min(subject)<>max(subject)
    UNION ALL
    SELECT review_pair FROM reviewed JOIN subject_separations ON region_id=id
        GROUP BY review_pair,decision HAVING min(subject)<>max(subject) AND min(side)<>max(side)";

pub fn unnamed(c: &Connection) -> Result<Value, String> {
    // Fetch all the crops for selection in one snapshot, without loading every
    // group's likely matches. Keep the gallery order and put the cover first.
    let sql = format!(
        "{MEMBERS}
        SELECT id,photo_id,x,y,w,h,recognizable,excluded,subject,kind,captured_at,body_only,cat_head
        FROM members WHERE label IS NULL AND suggestion IS NULL
        WINDOW g AS (PARTITION BY subject)
        ORDER BY count(*) OVER g DESC, max(recognizable+w*h) OVER g DESC, subject,
                 recognizable+w*h DESC, captured_at DESC, photo_id, id"
    );
    let mut groups = Vec::new();
    for (key, kind, member) in rows(c, &sql, [], |row| {
        Ok((row.get(8)?, row.get(9)?, appearance(row)?))
    })? {
        add_member(&mut groups, key, kind, member);
    }
    Ok(json!(groups))
}

pub fn recommendations(c: &Connection) -> Result<Value, String> {
    // Use the gallery's whole-group cache check and side order. Fetch only the
    // appearances in complete pairs, without doing the detail match search.
    let sql = format!(
        "{MEMBERS}, grouped AS MATERIALIZED (
            SELECT subject,kind,count(DISTINCT photo_id) AS photos,
                   max(recognizable+w*h) AS quality,{MATCH_PAIR} AS review_pair
            FROM members LEFT JOIN subject_matches ON region_id=id
            GROUP BY subject HAVING review_pair IS NOT NULL AND min(recognizable)
        ), paired AS (
            SELECT review_pair FROM grouped GROUP BY review_pair
            HAVING count(*)=2 AND min(kind)=max(kind)
        ), reviewed AS MATERIALIZED (
            SELECT m.id,m.photo_id,m.x,m.y,m.w,m.h,m.recognizable,m.excluded,m.captured_at,
                   m.subject,m.kind,m.body_only,m.cat_head,g.review_pair,g.photos,g.quality
            FROM members m JOIN grouped g USING(subject) JOIN paired USING(review_pair)
        )
        SELECT id,photo_id,x,y,w,h,recognizable,excluded,review_pair,subject,kind,captured_at,body_only,cat_head
        FROM reviewed WHERE review_pair NOT IN ({CONFLICTS})
        ORDER BY review_pair,photos DESC,quality DESC,subject,captured_at DESC,photo_id,id"
    );
    let mut pairs = BTreeMap::<i64, Vec<ReviewGroup>>::new();
    for (rank, key, kind, member) in rows(c, &sql, [], |row| {
        Ok((row.get(8)?, row.get(9)?, row.get(10)?, appearance(row)?))
    })? {
        add_member(pairs.entry(rank).or_default(), key, kind, member);
    }
    Ok(json!(pairs.into_values().collect::<Vec<_>>()))
}

#[derive(Serialize)]
struct ReviewGroup {
    key: String,
    kind: String,
    members: Vec<Value>,
}

fn add_member(groups: &mut Vec<ReviewGroup>, key: String, kind: String, member: Value) {
    if let Some(group) = groups.last_mut().filter(|g| g.key == key) {
        group.members.push(member);
    } else {
        groups.push(ReviewGroup {
            key,
            kind,
            members: vec![member],
        });
    }
}

pub(super) fn edit(c: &Connection, input: &Value) -> StoreResult<()> {
    let pairs = input["pairs"]
        .as_array()
        .filter(|pairs| (1..=MAX_PAIRS).contains(&pairs.len()))
        .ok_or_else(|| format!("Choose between 1 and {MAX_PAIRS} pairs to review"))?;
    let mut decisions = Vec::with_capacity(pairs.len());
    for pair in pairs {
        let separate = match pair["op"].as_str() {
            Some("merge") => false,
            Some("separate") => true,
            _ => return Err("Unknown pair operation".into()),
        };
        let left = selection(pair, "ids")?;
        let right = selection(pair, "target_ids")?;
        if pair["ids"].as_array().map(Vec::len) != Some(left.len())
            || pair["target_ids"].as_array().map(Vec::len) != Some(right.len())
        {
            return Err(CHANGED.into());
        }
        decisions.push((
            separate,
            [
                (text(pair, "key", ID_LIMIT)?, left),
                (text(pair, "target", ID_LIMIT)?, right),
            ],
        ));
    }
    let groups: Vec<_> = decisions
        .iter()
        .flat_map(|(_, groups)| groups.iter().map(|(key, ids)| (*key, ids)))
        .collect();
    validate(c, &groups)?;
    for (separate, [(_, left), (_, right)]) in &decisions {
        decide_unnamed(c, *separate, left, right)?;
    }
    invalidate_matches(c, groups.into_iter().flat_map(|(_, ids)| ids))
}

// The worker can recommend different partners while the dialog is open. Check
// exact memberships and current conflicts, not whether the ranks still agree.
// Load the selected groups together so a batch only scans the membership view once.
pub(super) fn validate(c: &Connection, groups: &[(&str, &HashSet<String>)]) -> StoreResult<()> {
    let keys: Vec<_> = groups.iter().map(|(key, _)| *key).collect();
    if keys.iter().collect::<HashSet<_>>().len() != keys.len() {
        return Err(CHANGED.into());
    }
    let sql = format!(
        "{MEMBERS}, requested AS MATERIALIZED (
            SELECT key AS slot,value AS subject FROM json_each(?1)
        ), reviewed AS MATERIALIZED (
            SELECT id,photo_id,subject,kind,label,suggestion,excluded,recognizable,group_size,
                   slot,slot/2 AS review_pair,count(*) OVER (PARTITION BY subject) AS size
            FROM members CROSS JOIN requested USING(subject)
            LEFT JOIN subject_matches ON region_id=id
        )
        SELECT id,slot FROM reviewed WHERE review_pair NOT IN (
            SELECT review_pair FROM reviewed WHERE label IS NOT NULL OR suggestion IS NOT NULL
                OR excluded OR NOT recognizable OR size<>group_size
            UNION ALL
            SELECT review_pair FROM reviewed GROUP BY review_pair HAVING min(kind)<>max(kind)
            UNION ALL {CONFLICTS}
        )"
    );
    let mut stmt = c.prepare_cached(&sql)?;
    let mut rows = stmt.query([serde_json::to_string(&keys)?])?;
    let mut found = 0;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let slot: u16 = row.get(1)?;
        if !groups[usize::from(slot)].1.contains(&id) {
            return Err(CHANGED.into());
        }
        found += 1;
    }
    // Each id can only belong to one subject. Together with distinct keys and
    // the subset check above, this also rejects overlaps in the submitted ids.
    if found != groups.iter().map(|(_, ids)| ids.len()).sum::<usize>() {
        return Err(CHANGED.into());
    }
    Ok(())
}
