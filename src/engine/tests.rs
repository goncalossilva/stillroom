use std::error::Error;
use std::path::Path;

use jiff::{SignedDuration, Timestamp};
use rusqlite::params;
use serde_json::{Value, json};
use tempfile::tempdir;

use super::{action, connect, edit_subject, image, init, pull, signal, state_page, thumb};
use crate::catalog::subjects;
use crate::selection::Planner;
use crate::timestamps::{parse, stamp};

type Test = Result<(), Box<dyn Error>>;
const ORIGIN: &str = "http://192.168.1.10:13536";

fn register(db: &Path, frame: &str, wake: &str) -> Test {
    connect(db)?.execute("INSERT INTO frames(id,name,host,orientation,width,height,token,next_wake) VALUES(?,?,'192.168.1.25','landscape',36,24,?,?)",params![frame,frame,frame,wake])?;
    Ok(())
}
fn import(db: &Path, id: &str) -> Test {
    let root = db.parent().ok_or("missing root")?;
    let mut files = Vec::new();
    for sub in ["thumbs", "sources"] {
        let directory = root.join(sub).join(&id[..2]);
        std::fs::create_dir_all(&directory)?;
        let f = directory.join(format!("{id}.jpg"));
        std::fs::write(&f, include_bytes!("../../worker/tests/fixtures/cat.jpg"))?;
        files.push(f);
    }
    connect(db)?.execute(
        "INSERT INTO photos(id,width,height,thumb,source) VALUES(?,100,100,?,?)",
        params![id, files[0].to_str(), files[1].to_str()],
    )?;
    Ok(())
}

#[test]
fn subject_preference_edits_invalidate_plans_without_touching_reviews_or_offers() -> Test {
    let dir = tempdir()?;
    let db = dir.path().join("db");
    init(&db)?;
    register(&db, "hall", "2026-06-24T05:00:00Z")?;
    let c = connect(&db)?;
    c.execute_batch(
        "INSERT INTO photos(id,width,height,thumb,source,captured_at)
         VALUES ('a',100,100,'','','2026-01-01'),('b',100,100,'','','2026-01-02'),('c',100,100,'','',NULL);
         INSERT INTO regions(id,photo_id,kind,x,y,w,h,embedding,suggested_name)
         SELECT id,id,'person',0,0,.2,.3,x'01',CASE WHEN id='c' THEN 'Rosa' END FROM photos;
         INSERT INTO labels VALUES ('a','Rosa'),('b','ROSA');
         INSERT INTO subject_matches VALUES ('b',1,1),('c',1,1);
         INSERT INTO rejections VALUES ('a','Rejected');
         INSERT INTO subject_separations VALUES ('a','apart',0),('b','apart',1);
         INSERT INTO plans(frame_id,slot,photo_id,reason) VALUES ('hall','next','b','plan');
         INSERT INTO deliveries(frame_id,slot,pull_id,photo_id,offered_at,next_wake,expires_at,reason,width,height,orientation)
         VALUES ('hall','now','offered','a','now','next','later','offer',36,24,'landscape');",
    )?;
    let state = || {
        c.query_row(
            "SELECT library_revision,(SELECT count(*) FROM plans) FROM config",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )
    };
    let review = || {
        c.query_row(
            "SELECT json_array(
                (SELECT json_group_object(region_id,name) FROM labels),
                (SELECT json_group_object(id,suggested_name) FROM regions),
                (SELECT json_group_object(region_id,name) FROM rejections),
                (SELECT json_group_object(region_id,side) FROM subject_separations),
                (SELECT json_group_object(region_id,pair) FROM subject_matches),
                (SELECT json_group_object(pull_id,json_array(photo_id,confirmed,next_wake)) FROM deliveries))",
            [],
            |r| r.get::<_, String>(0),
        )
    };
    let before = review()?;
    let group = &subjects::list(&c)?[0];
    let edit = json!({"op":"edit","key":group["key"],"ids":["a","b"],"name":group["name"],
        "previous_name":group["name"],"previous_preference":"normal","preference":"favorite"});
    let (revision, plans) = state()?;
    assert_eq!(plans, 1);
    for (field, invalid) in [
        ("ids", json!(["a"])),
        ("ids", json!(["a", "b", "b"])),
        ("ids", json!(["a", "b", "c"])),
        ("previous_name", json!("RoSa")),
        ("previous_preference", json!("more_often")),
        ("previous_preference", Value::Null),
        ("preference", json!("often")),
        ("name", json!(" ")),
    ] {
        let mut stale = edit.clone();
        stale[field] = invalid;
        assert!(edit_subject(&db, &stale).is_err(), "accepted {stale}");
    }
    assert_eq!(state()?, (revision, 1));
    assert_eq!(review()?, before);
    assert!(!edit_subject(&db, &edit)?);
    assert_eq!(state()?, (revision + 1, 0));
    assert_eq!(review()?, before);
    assert_eq!(subjects::list(&c)?[0]["preference"], "favorite");
    assert_eq!(edit_subject(&db, &edit), Err(subjects::CHANGED.into()));

    let mut rename = edit;
    rename["previous_preference"] = json!("favorite");
    rename["preference"] = json!("more_often");
    rename["name"] = json!("Rosie");
    assert!(edit_subject(&db, &rename)?);
    let group = &subjects::list(&c)?[0];
    assert_eq!(group["name"], "Rosie");
    assert_eq!(group["preference"], "more_often");
    assert_eq!(edit_subject(&db, &rename), Err(subjects::CHANGED.into()));

    rename["key"] = group["key"].clone();
    rename["previous_name"] = json!("Rosie");
    rename["name"] = json!("ROSIE");
    rename["previous_preference"] = json!("more_often");
    assert!(edit_subject(&db, &rename)?);
    let group = &subjects::list(&c)?[0];
    assert_eq!(group["name"], "ROSIE");
    assert_eq!(group["key"], rename["key"]);
    assert_eq!(group["preference"], "more_often");

    rename["preference"] = json!("normal");
    assert_eq!(edit_subject(&db, &rename), Err(subjects::CHANGED.into()));
    rename["previous_name"] = json!("ROSIE");
    assert!(!edit_subject(&db, &rename)?);
    assert_eq!(subjects::list(&c)?[0]["preference"], "normal");
    assert_eq!(
        c.query_row("SELECT count(*) FROM subject_preferences", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    Ok(())
}

#[test]
fn subject_review_batch_saves_independent_decisions_or_changes_nothing() -> Test {
    let dir = tempdir()?;
    let db = dir.path().join("db");
    init(&db)?;
    let c = connect(&db)?;
    c.execute_batch(
        "INSERT INTO photos(id,width,height,thumb,source)
         SELECT value,100,100,'','' FROM json_each('[\"a\",\"b\",\"c\",\"d\",\"e\",\"f\"]');
         INSERT INTO regions(id,photo_id,kind,x,y,w,h,embedding)
         SELECT id,CASE WHEN id='c' THEN 'a' ELSE id END,'person',0,0,.2,.3,x'01' FROM photos;
         INSERT INTO subject_matches VALUES ('a',1,1),('b',1,1),('c',2,1),('d',2,1),('e',3,1),('f',3,1);
         INSERT INTO subject_separations VALUES ('a','existing',0),('c','existing',1);",
    )?;
    let review = json!({"op":"review", "pairs":[
        {"op":"merge", "key":"person:single:a", "ids":["a"],
         "target":"person:single:b", "target_ids":["b"], "recommended":false, "name":"Ignored"},
        {"op":"separate", "key":"person:single:c", "ids":["c"],
         "target":"person:single:d", "target_ids":["d"]}
    ]});
    let initial = subjects::recommendations(&c)?;
    let mut stale = review.clone();
    stale["pairs"][1]["target_ids"] = json!(["e"]);
    assert_eq!(edit_subject(&db, &stale), Err(subjects::CHANGED.into()));

    let mut overlap = review.clone();
    overlap["pairs"][1]["target"] = json!("person:single:a");
    overlap["pairs"][1]["target_ids"] = json!(["a"]);
    assert_eq!(edit_subject(&db, &overlap), Err(subjects::CHANGED.into()));

    let mut unknown = review.clone();
    unknown["pairs"][1]["op"] = json!("name");
    assert_eq!(
        edit_subject(&db, &unknown),
        Err("Unknown pair operation".into())
    );

    // A same-photo conflict in the second pair vetoes the first merge as well.
    c.execute("UPDATE regions SET photo_id='a' WHERE id='d'", [])?;
    assert_eq!(edit_subject(&db, &review), Err(subjects::CHANGED.into()));
    c.execute("UPDATE regions SET photo_id='d' WHERE id='d'", [])?;

    // The batch merge cannot opt out of recommended guards.
    c.execute("UPDATE photos SET excluded=1 WHERE id='b'", [])?;
    assert_eq!(edit_subject(&db, &review), Err(subjects::CHANGED.into()));
    c.execute("UPDATE photos SET excluded=0 WHERE id='b'", [])?;
    assert_eq!(subjects::recommendations(&c)?, initial);

    // A changed rank (or missing cached partner) alone isn't stale. The two
    // separate decisions can involve appearances from the same photo as long
    // as neither pair itself conflicts.
    c.execute("DELETE FROM subject_matches WHERE region_id='b'", [])?;
    register(&db, "hall", "2026-06-24T05:00:00Z")?;
    Planner::new(&c)?.ensure_plans(Timestamp::MIN)?;
    let planned = || c.query_row("SELECT count(*) FROM plans", [], |r| r.get::<_, i64>(0));
    edit_subject(&db, &review)?;
    assert_eq!(planned()?, 1);
    assert_eq!(
        subjects::detail(&c, "a")?["key"],
        subjects::detail(&c, "b")?["key"]
    );
    assert_ne!(
        subjects::detail(&c, "c")?["key"],
        subjects::detail(&c, "d")?["key"]
    );
    assert_eq!(subjects::recommendations(&c)?, json!([initial[2]]));
    assert_eq!(
        c.query_row("SELECT count(*) FROM labels", [], |r| r.get::<_, i64>(0))?,
        0
    );
    assert!(c.query_row(
        "SELECT EXISTS(SELECT 1 FROM subject_separations l JOIN subject_separations r USING(decision)
         WHERE l.region_id='c' AND r.region_id='d' AND l.side<>r.side)",
        [],
        |r| r.get::<_, bool>(0)
    )?);
    assert_eq!(edit_subject(&db, &review), Err(subjects::CHANGED.into()));
    edit_subject(
        &db,
        &json!({"op":"name", "key":subjects::detail(&c, "a")?["key"], "ids":["a","b"], "name":"Ana"}),
    )?;
    assert_eq!(planned()?, 0);
    Ok(())
}

#[test]
fn assign_existing_name_to_groups_and_singles_preserves_review_state() -> Test {
    let dir = tempdir()?;
    let db = dir.path().join("db");
    init(&db)?;
    let c = connect(&db)?;
    c.execute_batch(
        "INSERT INTO photos(id,width,height,thumb,source)
         SELECT value,100,100,'','' FROM json_each('[\"a\",\"b\",\"c\",\"d\",\"e\",\"f\",\"g\",\"cat\"]');
         UPDATE photos SET excluded=1 WHERE id='b';
         INSERT INTO regions(id,photo_id,kind,x,y,w,h,embedding)
         SELECT id,CASE WHEN id='e' THEN 'a' ELSE id END,
                CASE WHEN id='cat' THEN 'cat' ELSE 'person' END,
                0,0,.2,.3,CASE WHEN id<>'b' THEN x'01' END FROM photos;
         UPDATE regions SET cluster_id='auto:pair' WHERE id IN ('a','g');
         UPDATE regions SET w=.25 WHERE id='a';
         UPDATE regions SET cluster_id='auto:only' WHERE id='b';
         UPDATE regions SET w=.4 WHERE id='c';
         UPDATE regions SET suggested_name='Ana' WHERE id='e';
         UPDATE regions SET cluster_id='auto:other',suggested_name='Unsupported' WHERE id='f';
         INSERT INTO labels VALUES ('c','Ana'),('d','ANA'),('cat','Ana');
         INSERT INTO rejections VALUES ('a','Ana');
         INSERT INTO subject_separations VALUES ('a','earlier',0),('c','earlier',1);
         INSERT INTO subject_matches VALUES ('a',1,2),('g',2,1),('f',2,1);",
    )?;
    let gallery = subjects::list(&c)?;
    let gallery = gallery.as_array().ok_or("expected groups")?;
    let group = |id| {
        gallery
            .iter()
            .find(|g| g["cover"]["id"] == id)
            .ok_or("missing group")
    };
    assert_eq!(group("a")?["count"], 2);
    assert_eq!(group("a")?["key"], "person:auto:pair");
    assert_eq!(group("b")?["key"], "person:auto:only");
    assert_eq!(group("b")?["cover"]["excluded"], true);
    assert_eq!(group("b")?["cover"]["recognizable"], false);
    assert_eq!(group("c")?["suggestions"], 1);
    let mut assign = json!({"op":"assign", "groups":[
            reviewed_group("person:auto:pair", &["g", "a"]),
            reviewed_group("person:auto:only", &["b"]),
        ], "target":group("c")?["key"], "target_ids":["d","c"]});
    assign["groups"][0]["members"][1]["w"] = json!(0.25);
    assign["groups"][1]["members"][0]["h"] = json!(0.30000000000000004);
    let mut suggested_source = assign.clone();
    suggested_source["groups"][1] = reviewed_group("person:single:e", &["e"]);
    let mut suggested_target = assign.clone();
    suggested_target["target_ids"] = json!(["c", "d", "e"]);
    for invalid in [suggested_source, suggested_target] {
        assert_eq!(edit_subject(&db, &invalid), Err(subjects::CHANGED.into()));
    }
    edit_subject(&db, &assign)?;
    let labels: String = c.query_row(
        "SELECT json_group_object(region_id,name) FROM labels",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(
        serde_json::from_str::<Value>(&labels)?,
        json!({"a":"Ana", "b":"Ana", "c":"Ana", "d":"ANA", "g":"Ana", "cat":"Ana"})
    );
    assert!(c.query_row(
        "SELECT
          NOT EXISTS(SELECT 1 FROM regions WHERE id IN ('a','b','g') AND cluster_id IS NOT NULL)
          AND (SELECT suggested_name='Ana' FROM regions WHERE id='e')
          AND (SELECT cluster_id='auto:other' AND suggested_name='Unsupported' FROM regions WHERE id='f')
          AND EXISTS(SELECT 1 FROM rejections WHERE region_id='a' AND name='Ana')
          AND (SELECT count(*)=2 FROM subject_separations WHERE decision='earlier')
          AND NOT EXISTS(SELECT 1 FROM subject_matches)",
        [], |r| r.get::<_, bool>(0),
    )?);
    assert_eq!(edit_subject(&db, &assign), Err(subjects::CHANGED.into()));
    Ok(())
}

#[test]
fn assign_rejects_stale_membership_duplicates_and_photo_conflicts_without_writing() -> Test {
    let dir = tempdir()?;
    let db = dir.path().join("db");
    init(&db)?;
    let c = connect(&db)?;
    c.execute_batch(
        "INSERT INTO photos(id,width,height,thumb,source)
         SELECT value,100,100,'','' FROM json_each('[\"a\",\"b\",\"c\",\"d\",\"cat\",\"group\",\"hidden\",\"member\",\"extra\"]');
         UPDATE photos SET available=0 WHERE id='hidden';
         INSERT INTO regions(id,photo_id,kind,x,y,w,h)
         SELECT id,id,CASE WHEN id='cat' THEN 'cat' ELSE 'person' END,0,0,.2,.3 FROM photos;
         UPDATE regions SET cluster_id='auto:pair' WHERE id IN ('a','member');
         UPDATE regions SET embedding=x'01' WHERE id='a';
         UPDATE regions SET cluster_id='auto:only' WHERE id='b';
         UPDATE regions SET cluster_id='auto:group' WHERE id='group';
         INSERT INTO regions(id,photo_id,kind,x,y,w,h,cluster_id) VALUES
             ('other','group','person',0,0,.2,.3,'auto:group'),
             ('same-a','a','person',0,0,.2,.3,NULL),
             ('same-c','c','person',0,0,.2,.3,NULL);
         INSERT INTO labels VALUES ('c','Ana'),('d','Bea');",
    )?;
    let pair = reviewed_group("person:auto:pair", &["a", "member"]);
    let single = reviewed_group("person:auto:only", &["b"]);
    let assign = json!({"op":"assign", "groups":[pair,single],
        "target":"person:name:ana", "target_ids":["c"]});
    let new_name = json!({"op":"assign", "groups":assign["groups"], "name":"New name"});
    let only_cover = reviewed_group("person:auto:pair", &["a"]);
    for groups in [
        json!([only_cover, single]),
        json!([
            only_cover,
            reviewed_group("person:auto:pair", &["member"]),
            single
        ]),
        json!([reviewed_group("person:auto:pair", &["a", "a"]), single]),
        json!([pair, reviewed_group("person:auto:only", &["b", "a"])]),
        json!([
            reviewed_group("person:auto:pair ", &["a", "member"]),
            single
        ]),
        json!([pair, reviewed_group("cat:single:cat", &["cat"])]),
        json!([pair, reviewed_group("person:name:bea", &["d"])]),
        json!([pair, reviewed_group("person:single:hidden", &["hidden"])]),
        json!([
            pair,
            reviewed_group("person:auto:group", &["group", "other"])
        ]),
        json!([pair, reviewed_group("person:single:same-a", &["same-a"])]),
    ] {
        for mut invalid in [assign.clone(), new_name.clone()] {
            invalid["groups"] = groups.clone();
            assert_eq!(
                edit_subject(&db, &invalid),
                Err(subjects::CHANGED.into()),
                "{invalid}"
            );
        }
    }
    for (field, value) in [
        (
            "groups",
            json!([pair, reviewed_group("person:single:same-c", &["same-c"])]),
        ),
        ("target", json!("person:name:bea")),
        ("target", json!("person:name:Ana")),
        ("target_ids", json!(["c", "c"])),
        ("target_ids", json!(["c", "d"])),
        ("target_ids", json!(["c", "member"])),
    ] {
        let mut invalid = assign.clone();
        invalid[field] = value;
        assert_eq!(
            edit_subject(&db, &invalid),
            Err(subjects::CHANGED.into()),
            "{invalid}"
        );
    }
    let mut unnamed = assign.clone();
    unnamed["target"] = json!("person:single:extra");
    unnamed["target_ids"] = json!(["extra"]);
    assert_eq!(edit_subject(&db, &unnamed), Err(subjects::CHANGED.into()));

    // An incomplete target review must not be interpreted as a new-name request.
    for (field, value) in [
        ("target", &assign["target"]),
        ("target_ids", &assign["target_ids"]),
    ] {
        let mut incomplete = new_name.clone();
        incomplete[field] = value.clone();
        assert!(edit_subject(&db, &incomplete).is_err(), "{incomplete}");
    }

    for (change, restore) in [
        // The group gained an appearance that wasn't reviewed.
        (
            "UPDATE regions SET cluster_id='auto:pair' WHERE id='extra'",
            "UPDATE regions SET cluster_id=NULL WHERE id='extra'",
        ),
        // The worker moved appearances between groups without changing the selected IDs or keys.
        (
            "UPDATE regions SET cluster_id=CASE WHEN id='b' THEN 'auto:pair' ELSE 'auto:only' END WHERE id IN ('b','member')",
            "UPDATE regions SET cluster_id=CASE WHEN id='member' THEN 'auto:pair' ELSE 'auto:only' END WHERE id IN ('b','member')",
        ),
        // Recovered face geometry can change for a member that wasn't the cover.
        (
            "UPDATE regions SET x=.25, w=.1, h=.1, embedding=x'02' WHERE id='member'",
            "UPDATE regions SET x=0, w=.2, h=.3, embedding=NULL WHERE id='member'",
        ),
    ] {
        c.execute(change, [])?;
        assert_eq!(edit_subject(&db, &assign), Err(subjects::CHANGED.into()));
        assert_eq!(edit_subject(&db, &new_name), Err(subjects::CHANGED.into()));
        c.execute(restore, [])?;
    }

    c.execute("UPDATE labels SET name='Ana' WHERE region_id='d'", [])?;
    assert_eq!(edit_subject(&db, &assign), Err(subjects::CHANGED.into()));
    assert!(c.query_row(
        "SELECT count(*)=2 AND min(name)='Ana' AND max(name)='Ana' FROM labels",
        [],
        |r| r.get::<_, bool>(0)
    )?);
    assert!(c.query_row(
        "SELECT cluster_id='auto:pair' FROM regions WHERE id='member'",
        [],
        |r| r.get::<_, bool>(0)
    )?);
    Ok(())
}

#[test]
fn assign_new_name_to_groups_and_singles_checks_collisions() -> Test {
    let dir = tempdir()?;
    let db = dir.path().join("db");
    init(&db)?;
    let c = connect(&db)?;
    c.execute_batch(
        "INSERT INTO photos(id,width,height,thumb,source)
         SELECT value,100,100,'','' FROM json_each('[\"a\",\"b\",\"c\",\"cat\",\"g\"]');
         UPDATE photos SET available=0 WHERE id='cat';
         INSERT INTO regions(id,photo_id,kind,x,y,w,h)
         SELECT id,id,CASE WHEN id='cat' THEN 'cat' ELSE 'person' END,0,0,.2,.3 FROM photos;
         UPDATE regions SET cluster_id='auto:pair' WHERE id IN ('a','g');
         INSERT INTO labels VALUES ('cat','Miso');",
    )?;
    let assign = json!({"op":"assign", "groups":[
        reviewed_group("person:single:b", &["b"]),
        reviewed_group("person:auto:pair", &["a", "g"]),
    ], "name":"  aNa  "});
    // Another edit can create the name after the user chose it as a new name.
    edit_subject(
        &db,
        &json!({"op":"name", "key":"person:single:c", "ids":["c"], "name":"Ana"}),
    )?;
    assert_eq!(edit_subject(&db, &assign), Err(subjects::CHANGED.into()));

    for name in [json!("  mIsO  "), json!("  "), json!("x".repeat(121))] {
        let mut invalid = assign.clone();
        invalid["name"] = name;
        assert!(edit_subject(&db, &invalid).is_err(), "{invalid}");
    }
    let flat = json!({"op":"assign", "ids":["b"], "boxes":[[0,0,0.2,0.3]], "name":"Bea"});
    assert!(edit_subject(&db, &flat).is_err());
    assert!(c.query_row("SELECT count(*)=2 FROM labels", [], |r| r.get::<_, bool>(0))?);

    let mut available = assign;
    available["name"] = json!("  Bea  ");
    edit_subject(&db, &available)?;
    let labels: String = c.query_row(
        "SELECT json_group_object(region_id,name) FROM labels",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(
        serde_json::from_str::<Value>(&labels)?,
        json!({"a":"Bea", "b":"Bea", "c":"Ana", "cat":"Miso", "g":"Bea"})
    );
    assert_eq!(
        subjects::detail(&c, "a")?["members"]
            .as_array()
            .map(Vec::len),
        Some(3)
    );
    assert_eq!(edit_subject(&db, &available), Err(subjects::CHANGED.into()));
    Ok(())
}

#[test]
fn assign_limits_total_appearances_across_groups() -> Test {
    let dir = tempdir()?;
    let db = dir.path().join("db");
    init(&db)?;
    let c = connect(&db)?;
    c.execute_batch(
        "WITH RECURSIVE ids(id) AS (SELECT 1 UNION ALL SELECT id+1 FROM ids WHERE id<1001)
         INSERT INTO photos(id,width,height,thumb,source) SELECT id,100,100,'','' FROM ids;
         INSERT INTO regions(id,photo_id,kind,x,y,w,h,cluster_id)
         SELECT id,id,'person',0,0,.2,.3,CASE WHEN id<>'1001' THEN 'auto:batch' END FROM photos;",
    )?;
    let mut assign = json!({"op":"assign", "name":"Ana", "groups":[
        {"key":"person:auto:batch", "members":
            (1..=1000).map(|id| reviewed_appearance(&id.to_string())).collect::<Vec<_>>()},
        reviewed_group("person:single:1001", &["1001"]),
    ]});
    assert_eq!(
        edit_subject(&db, &assign),
        Err("Select at most 1000 appearances at a time".into())
    );
    assert!(
        c.query_row("SELECT NOT EXISTS(SELECT 1 FROM labels)", [], |r| r
            .get::<_, bool>(0))?
    );
    assign["groups"]
        .as_array_mut()
        .ok_or("expected groups")?
        .pop();
    edit_subject(&db, &assign)?;
    assert_eq!(
        c.query_row("SELECT count(*) FROM labels", [], |r| r.get::<_, i64>(0))?,
        1000
    );
    Ok(())
}

fn reviewed_group(key: &str, ids: &[&str]) -> Value {
    json!({"key":key, "members":ids.iter().map(|id| reviewed_appearance(id)).collect::<Vec<_>>()})
}

fn reviewed_appearance(id: &str) -> Value {
    json!({"id":id, "x":0, "y":0, "w":0.2, "h":0.3})
}

#[test]
fn default_refresh_time_applies_only_to_new_catalogs() -> Test {
    let dir = tempdir()?;
    let db = dir.path().join("db");
    init(&db)?;
    assert_eq!(state_page(&db, 0)?["settings"]["times"], json!(["04:00"]));

    connect(&db)?.execute("UPDATE config SET times='[\"09:00\"]'", [])?;
    let wake = "2027-06-24T08:00:00Z";
    register(&db, "hall", wake)?;
    init(&db)?;
    let state = state_page(&db, 0)?;
    assert_eq!(state["settings"]["times"], json!(["09:00"]));
    assert_eq!(state["frames"][0]["next_wake"], wake);
    Ok(())
}

#[test]
fn calendar_state_uses_the_local_year_for_calculated_dates() -> Test {
    let dir = tempdir()?;
    let db = dir.path().join("db");
    init(&db)?;
    let c = connect(&db)?;
    c.execute("UPDATE config SET timezone='Asia/Tokyo'", [])?;
    let state = super::state_page_at(&c, 0, parse("2026-12-31T15:00:00Z")?)?;
    assert_eq!(state["today"], "2027-01-01");
    assert_eq!(
        state["calculated"],
        json!({
            "easter": ["2027-03-28", "2028-04-16", "2029-04-01"],
            "carnival": ["2027-02-09", "2028-02-29", "2029-02-13"],
            "first_sunday_of_may": ["2027-05-02", "2028-05-07", "2029-05-06"],
        })
    );
    Ok(())
}

#[test]
fn frame_links_follow_the_registration_when_rooms_are_reordered() -> Test {
    let dir = tempdir()?;
    let db = dir.path().join("db");
    init(&db)?;
    let slot = stamp(Timestamp::now() + SignedDuration::from_hours(1));
    register(&db, "Hall", &slot)?;
    register(&db, "Den", &slot)?;
    let before = state_page(&db, 0)?;
    connect(&db)?.execute_batch(
        "UPDATE plans SET reason='Cached pick' WHERE frame_id='Den';
         UPDATE frames SET snapshot=x'1234' WHERE id='Den';",
    )?;
    let link = &before["frames"][0]["link_id"];
    assert!(link.is_number());
    assert_ne!(link, &before["frames"][1]["link_id"]);
    action(
        &db,
        ORIGIN,
        &json!({"op":"frame_update", "id":"Den", "name":"Study", "orientation":"landscape", "smart_enhance":true}),
    )?;
    let after = state_page(&db, 0)?;
    assert_eq!(after["frames"][1]["name"], "Study");
    assert_eq!(&after["frames"][1]["link_id"], link);
    assert_eq!(after["frames"][1]["smart_enhance"], true);
    assert_eq!(after["frames"][1]["preview"]["reason"], "Cached pick");
    assert_eq!(super::snapshot(&db, "Den")?, [0x12, 0x34]);
    Ok(())
}

#[test]
fn crop_weights_current_suggestions_like_labels_and_keeps_unlabeled_bodies() -> Test {
    let c = rusqlite::Connection::open_in_memory()?;
    c.execute_batch(crate::catalog::SCHEMA)?;
    c.execute_batch(
        "INSERT INTO photos(id,width,height,thumb,source)
         SELECT value,1600,800,'','' FROM json_each('[\"group\",\"first\",\"second\"]');
         INSERT INTO regions(id,photo_id,kind,x,y,w,h,model,embedding)
         SELECT id,id,'cat',.1,.2,.1,.2,'pet',x'01' FROM photos;
         INSERT INTO labels VALUES ('first','Pip'),('second','Pip');
         UPDATE regions SET suggested_name='Pip' WHERE id='group';
         INSERT INTO regions(id,photo_id,kind,x,y,w,h,model) VALUES
             ('body','group','person',.7,.1,.2,.8,'yolox22-person:v3'),
             ('background','group','person',.8,.1,.04,.05,'yolox22-person:v3');",
    )?;
    // Only one side fits. The small cat outranks the larger body, but would
    // lose to two subjects if the background detection counted as well.
    let crop = || super::protocol::photo_crop(&c, "group", 480, 800, "portrait");
    let suggested = crop()?;
    assert!(suggested.x <= 0.1);
    c.execute("INSERT INTO rejections VALUES ('group','Pip')", [])?;
    assert!(crop()?.x > 0.5);
    c.execute("INSERT INTO labels VALUES ('group','Pip')", [])?;
    assert_eq!(crop()?, suggested);
    Ok(())
}

#[test]
fn smart_enhance_is_frozen_at_pull_not_first_download() -> Test {
    let dir = tempdir()?;
    let db = dir.path().join("db");
    init(&db)?;
    register(&db, "hall", &stamp(Timestamp::now()))?;
    let sources = dir.path().join("sources");
    std::fs::create_dir(&sources)?;
    let source = sources.join("dark.png");
    ::image::RgbImage::from_pixel(36, 24, ::image::Rgb([50; 3])).save(&source)?;
    connect(&db)?.execute(
        "INSERT INTO photos(id,width,height,source,thumb) VALUES('dark',36,24,?,'thumb')",
        [source.to_str().ok_or("invalid source path")?],
    )?;
    let offer = |id| pull(&db, ORIGIN, "hall", "wire", id, None, None);
    let download = |offer: &Value| -> Result<u8, Box<dyn Error>> {
        let file = offer["data"]["image_url"]
            .as_str()
            .and_then(|url| url.rsplit('/').next())
            .ok_or("no image")?;
        let pixels = ::image::open(image(&db, file)?)?.into_luma8();
        Ok(pixels.get_pixel(12, 18)[0])
    };
    let enhance = |enabled: bool| {
        action(
            &db,
            ORIGIN,
            &json!({"op":"frame_update", "id":"hall", "name":"hall", "orientation":"landscape", "smart_enhance":enabled}),
        )
    };
    let first = offer("first")?;
    enhance(true)?;
    assert_eq!(offer("first")?, first);
    let plain = download(&first)?;
    assert!(plain.abs_diff(50) <= 1);
    let second = offer("second")?;
    enhance(false)?;
    assert!(download(&second)?.abs_diff(66) <= 1);
    let state = state_page(&db, 0)?;
    assert_eq!(state["frames"][0]["smart_enhance"], false);
    let history = &state["frames"][0]["history"];
    assert_eq!(history[0]["smart_enhance"], true);
    assert_eq!(history[1]["smart_enhance"], false);
    Ok(())
}

#[test]
fn failure_and_successful_retry_update_the_next_pick_without_replacing_the_offer() -> Test {
    let dir = tempdir()?;
    let db = dir.path().join("db");
    init(&db)?;
    register(&db, "hall", &stamp(Timestamp::now()))?;
    import(&db, "aa")?;
    import(&db, "bb")?;
    let preview = || state_page(&db, 0).map(|s| s["frames"][0]["preview"]["photo_id"].clone());
    let offer = || pull(&db, ORIGIN, "hall", "wire", "pull", None, None);
    let first = offer()?;
    assert_eq!(preview()?, "bb");
    signal(&db, "hall", "pull", false)?;
    assert_eq!(preview()?, "aa");
    assert_eq!(offer()?, first);
    signal(&db, "hall", "pull", true)?;
    signal(&db, "hall", "pull", false)?;
    assert_eq!(preview()?, "bb");
    Ok(())
}

#[test]
fn replay_explains_only_the_visible_picks_without_replacing_them() -> Test {
    let dir = tempdir()?;
    let db = dir.path().join("db");
    init(&db)?;
    let wake = stamp(Timestamp::now() + SignedDuration::from_hours(1));
    register(&db, "hall", &wake)?;
    register(&db, "den", &wake)?;
    let c = connect(&db)?;
    for id in ["aa", "bb", "cc", "dd", "ee", "ff"] {
        import(&db, id)?;
    }
    c.execute_batch(
        "INSERT INTO regions(id,photo_id,kind,x,y,w,h,model)
             SELECT id,id,'cat',0,0,.4,.4,'manual' FROM photos;
         INSERT INTO labels SELECT id,id FROM regions;
         INSERT INTO subject_preferences VALUES('cat','cc','favorite'),('cat','dd','more_often')",
    )?;
    // Pull order differs from frame order. Later pulls plan the previous
    // frame's next photo with the remaining picks already reserved.
    for round in ["first", "second"] {
        for frame in ["hall", "den"] {
            pull(&db, ORIGIN, frame, frame, round, None, None)?;
            signal(&db, frame, round, true)?;
        }
    }
    let mut expected = state_page(&db, 0)?;
    let old = "Household rotation: Picked from 6 available photos.";
    c.execute("UPDATE deliveries SET reason=?", [old])?;
    c.execute("UPDATE plans SET reason=?", [old])?;
    let reconstructed = |reason: &mut Value| -> Test {
        let text = reason.as_str().ok_or("missing reason")?;
        *reason = json!(format!("Reconstructed: {text}"));
        Ok(())
    };
    for frame in expected["frames"].as_array_mut().ok_or("frames")? {
        frame["history"][1]["reason"] = json!(old);
        reconstructed(&mut frame["history"][0]["reason"])?;
        // Both acknowledgement timings pick the final unused photo for Den,
        // but the runner-up changes. Don't claim either comparison as fact.
        if frame["id"] == "den" {
            frame["preview"]["reason"] = json!(old);
        } else {
            reconstructed(&mut frame["preview"]["reason"])?;
        }
    }
    super::refresh_explanations(&db)?;
    let after = state_page(&db, 0)?;
    assert_eq!(after["frames"], expected["frames"]);
    assert_eq!(
        after["frame_revision"],
        expected["frame_revision"].as_i64().ok_or("revision")? + 1
    );

    // A changed winner or crop cannot justify rewriting the old explanation.
    c.execute(
        "UPDATE plans SET reason=?,photo_id=(SELECT photo_id FROM deliveries
         WHERE frame_id='hall' AND pull_id='second') WHERE frame_id='hall'",
        [old],
    )?;
    c.execute(
        "UPDATE deliveries SET reason=?,crop=NULL WHERE frame_id='den' AND pull_id='second'",
        [old],
    )?;
    let before = state_page(&db, 0)?;
    super::refresh_explanations(&db)?;
    assert_eq!(state_page(&db, 0)?, before);
    Ok(())
}

#[test]
fn actual_pull_reuses_household_preview_and_render_then_records_feedback() -> Test {
    let dir = tempdir()?;
    let db = dir.path().join("db");
    init(&db)?;
    let slot = stamp(Timestamp::now());
    register(&db, "hall", &slot)?;
    register(&db, "den", &slot)?;
    import(&db, &"a".repeat(64))?;
    import(&db, &"b".repeat(64))?;
    let previews = state_page(&db, 0)?;
    let frames = previews["frames"].as_array().ok_or("no frames")?;
    assert_ne!(
        frames[0]["preview"]["photo_id"],
        frames[1]["preview"]["photo_id"]
    );
    let preview = &frames
        .iter()
        .find(|f| f["id"] == "hall")
        .ok_or("missing hall")?["preview"];
    let hall = &preview["photo_id"];
    assert!(preview["crop"]["h"].as_f64().is_some_and(|h| h < 1.0));
    connect(&db)?.execute("UPDATE frames SET snapshot=x'1234' WHERE id='hall'", [])?;
    let offer = pull(
        &db,
        ORIGIN,
        "hall",
        "wire-hall",
        "first",
        Some(&slot),
        Some(75),
    )?;
    assert_eq!(offer["status"], 200);
    assert_eq!(
        offer,
        pull(
            &db,
            ORIGIN,
            "hall",
            "wire-hall",
            "retried",
            Some(&slot),
            Some(81)
        )?
    );
    assert_eq!(
        offer,
        pull(&db, ORIGIN, "hall", "wire-hall", "first", None, None)?
    );
    let file = offer["data"]["image_url"]
        .as_str()
        .and_then(|s| s.strip_prefix(&format!("{ORIGIN}/eink_images/")))
        .ok_or("no image")?;
    assert!(file.ends_with("_L.jpg"));
    connect(&db)?.execute("INSERT INTO regions(id,photo_id,kind,x,y,w,h,model) VALUES('face',?,'person',.4,.01,.1,.1,'yunet23:v2')", [hall.as_str().ok_or("missing photo")?])?;
    let rendered = image(&db, file)?;
    assert_eq!(::image::image_dimensions(&rendered)?, (24, 36));
    signal(&db, "hall", "retried", true)?;
    assert!(
        matches!(signal(&db, "den", "retried", true), Err(message) if message == "Unknown receipt")
    );
    assert!(matches!(
        pull(&db, ORIGIN, "hall", "wrong wire ID", "other", None, None),
        Err(message) if message == "Unknown frame"
    ));
    let state = state_page(&db, 0)?;
    let h = state["frames"]
        .as_array()
        .and_then(|fs| fs.iter().find(|f| f["id"] == "hall"))
        .ok_or("missing hall")?;
    assert_eq!(&h["history"][0]["photo_id"], hall);
    assert_eq!(h["history"][0]["confirmed"], true);
    assert_eq!(h["history"][0]["crop"], preview["crop"]);
    assert_eq!(h["history"][0]["reason"], preview["reason"]);
    assert_eq!(h["snapshot"], false);
    assert_eq!(h["history"].as_array().map(Vec::len), Some(1));
    assert_eq!(h["battery"], 81);
    action(
        &db,
        ORIGIN,
        &json!({"op":"exclude","photo_id":hall,"excluded":true}),
    )?;
    assert!(image(&db, file).is_err());
    let thumbnail = thumb(&db, hall.as_str().ok_or("photo id")?)?;

    // A stale selection must not partially remove files. A confirmed deletion revokes
    // even a cached rendition, but the frame can still acknowledge its original offer.
    let revision = state_page(&db, 0)?["library_revision"].clone();
    let stale = json!({"op":"photo_delete", "ids":[hall, "missing"]});
    assert!(action(&db, ORIGIN, &stale).is_err());
    assert_eq!(state_page(&db, 0)?["library_revision"], revision);
    assert!(rendered.exists() && thumbnail.exists());
    let ids = super::photo_ids(&db)?;
    action(&db, ORIGIN, &json!({"op":"photo_delete", "ids":ids}))?;
    assert_ne!(state_page(&db, 0)?["library_revision"], revision);
    assert!(!rendered.exists() && !thumbnail.exists());
    assert!(image(&db, file).is_err());
    signal(&db, "hall", "first", true)?;
    let state = state_page(&db, 0)?;
    assert_eq!(state["photo_total"], 0);
    assert!(
        state["frames"]
            .as_array()
            .ok_or("no frames")?
            .iter()
            .any(|frame| {
                let entry = &frame["history"][0];
                frame["id"] == "hall"
                    && entry["confirmed"] == true
                    && entry["photo_id"].is_null()
                    && entry["reason"].is_null()
            })
    );
    Ok(())
}
#[test]
fn cached_preview_does_not_apply_yesterdays_birthday_to_a_late_frame() -> Test {
    let dir = tempdir()?;
    let db = dir.path().join("db");
    init(&db)?;
    let before = parse("2027-06-23T22:59:00Z")?;
    let after = before + SignedDuration::from_mins(2); // Europe/Lisbon crosses midnight.
    register(&db, "hall", &stamp(before))?;
    register(&db, "kitchen", &stamp(after))?;
    import(&db, "ordinary")?;
    import(&db, "other")?;
    connect(&db)?.execute_batch(
        "INSERT INTO rules(id,title,kind,start,frame_ids,names,themes,priority) VALUES
         (1,'Household occasion','annual','06-23','[]','[]','[]',0),
         (2,'Birthday','annual','06-23','[\"hall\"]','[\"Ana\"]','[]',1),
         (3,'Kitchen occasion','annual','06-24','[\"kitchen\"]','[]','[]',1);",
    )?;
    let state = |now| super::transact(&db, |tx| super::state_page_at(tx, 0, now));
    let first = state(before)?;
    let hall = &first["frames"][0]["preview"];
    let kitchen = &first["frames"][1]["preview"];
    assert_eq!(hall["rule_id"], 2);
    assert_eq!(
        hall["photo_id"],
        Value::Null,
        "no confirmed birthday photos"
    );
    assert_eq!(
        kitchen["rule_id"], 3,
        "its scheduled day is already tomorrow"
    );
    let reserved = kitchen["photo_id"]
        .as_str()
        .ok_or("missing kitchen preview")?;

    // Both frames are due now. Replanning both would give hall the kitchen's photo.
    let late = state(after)?;
    let hall = &late["frames"][0]["preview"];
    assert_eq!(hall.get("rule_id"), Some(&Value::Null));
    assert_ne!(
        hall["photo_id"].as_str().ok_or("missing hall preview")?,
        reserved
    );
    assert_eq!(&late["frames"][1]["preview"], kitchen);
    assert_eq!(state(after)?["frames"], late["frames"]);
    Ok(())
}

#[test]
fn empty_cycle_still_has_next_wake_and_stale_paths_cannot_escape() -> Test {
    let dir = tempdir()?;
    let db = dir.path().join("db");
    init(&db)?;
    register(
        &db,
        "frame",
        &stamp(Timestamp::now() - SignedDuration::from_mins(1)),
    )?;
    let r = pull(&db, ORIGIN, "frame", "wire", "pull", None, None)?;
    assert_eq!(r["status"], 204);
    assert_eq!(r["data"]["image_url"], Value::Null);
    assert!(parse(r["data"]["next_cron_time"].as_str().ok_or("no next wake")?)? > Timestamp::now());
    // A retry after missing the following wake needs a new, future time on both sides.
    let c = connect(&db)?;
    c.execute_batch(
        "UPDATE frames SET next_wake='2020-01-01T00:00:00Z',snapshot=x'1234';
                     UPDATE deliveries SET next_wake='2020-01-01T00:00:00Z';",
    )?;
    let retry = pull(&db, ORIGIN, "frame", "wire", "pull", None, None)?;
    signal(&db, "frame", "pull", true)?;
    let state = state_page(&db, 0)?;
    assert_eq!(
        state["frames"][0]["next_wake"],
        retry["data"]["next_cron_time"]
    );
    assert_eq!(state["frames"][0]["snapshot"], true);
    assert!(image(&db, "../secret").is_err());
    Ok(())
}
