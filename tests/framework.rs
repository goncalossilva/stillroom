//! Exercise the shipped application and its official worker against one real WAL database.
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use rusqlite::Connection;
use serde_json::json;

type Test = Result<(), Box<dyn std::error::Error>>;
const ORIGIN: &str = "https://stillroom.example";
const HOST: &str = "stillroom.example";

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn binary(data: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_stillroom"));
    command
        .current_dir(data)
        .env("DATA_DIR", data)
        .env_remove("ADMIN_PASSWORD")
        .env_remove("APP_KEY")
        .env_remove("APP_URL");
    command
}

fn migrate(data: &Path) -> Test {
    let output = binary(data).args(["migrate", "--force"]).output()?;
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[test]
fn catalog_upgrade_preserves_photos_and_reviews_without_mount_state() -> Test {
    let data = tempfile::tempdir()?;
    migrate(data.path())?;
    let db = Connection::open(data.path().join("stillroom.sqlite3"))?;
    // Reproduce a populated pre-upgrade catalog with an old plan, not just an empty schema.
    db.execute_batch("
        DELETE FROM migrations WHERE migration LIKE '2026_%';
        DROP TRIGGER forget_unlabeled_subject;
        DROP TRIGGER forget_relabeled_subject;
        DROP INDEX labels_by_name;
        DROP TABLE subject_preferences;
        DROP VIEW classified_regions;
        DROP TRIGGER invalidate_crop;
        DROP TRIGGER invalidate_suggestion;
        DROP TRIGGER notify_import_date;
        ALTER TABLE photos DROP COLUMN date_source;
        ALTER TABLE photos DROP COLUMN date_override;
        ALTER TABLE config DROP COLUMN cadence_unit;
        ALTER TABLE config DROP COLUMN hourly_anchor;
        ALTER TABLE rules DROP COLUMN cadence_unit;
        UPDATE config SET cadence=3, times='[\"06:00\",\"15:00\"]';
        INSERT INTO rules(title,kind,start,frame_ids,names,themes,priority,cadence)
            VALUES('Holiday','annual','06-24','[]','[]','[]',1,2);
        ALTER TABLE photos DROP COLUMN filename;
        ALTER TABLE regions DROP COLUMN cluster_id;
        ALTER TABLE regions DROP COLUMN cat_head;
        ALTER TABLE regions DROP COLUMN manual_model;
        ALTER TABLE regions DROP COLUMN manual_conflict;
        ALTER TABLE frames DROP COLUMN version;
        ALTER TABLE frames DROP COLUMN snapshot;
        ALTER TABLE frames DROP COLUMN smart_enhance;
        ALTER TABLE deliveries DROP COLUMN crop;
        ALTER TABLE deliveries DROP COLUMN immediate;
        ALTER TABLE deliveries DROP COLUMN smart_enhance;
        CREATE TABLE worker_mount(slot INTEGER PRIMARY KEY,identity TEXT NOT NULL);
        CREATE TABLE paths (path TEXT PRIMARY KEY, photo_id TEXT NOT NULL REFERENCES photos(id));
        CREATE TABLE worker_stats (path TEXT PRIMARY KEY, size INTEGER, mtime INTEGER, ctime INTEGER, inode INTEGER);
        CREATE TABLE sessions (id TEXT PRIMARY KEY, payload TEXT);
        INSERT INTO sessions VALUES('old-session','old-data');
        INSERT INTO photos(id,width,height,source,thumb,embedding,model) VALUES('photo',10,20,'s','t',x'0000803f','siglip2-so400m-int8:catalog-v1');
        UPDATE photos SET captured_at='2012-01-19T13:00:00' WHERE id='photo';
        INSERT INTO paths VALUES('kitten.jpg','photo'),('album/trips/copy.jpg','photo');
        INSERT INTO worker_stats VALUES('kitten.jpg',42,1,2,3);
        INSERT INTO regions(id,photo_id,kind,x,y,w,h,embedding,model) VALUES('face','photo','person',0,0,1,1,x'cafe','sface');
        INSERT INTO regions(id,photo_id,kind,x,y,w,h,model) VALUES('drawn','photo','cat',.1,.2,.3,.4,'manual');
        INSERT INTO labels VALUES('face','Ana'),('drawn','Mittens');
        INSERT INTO themes(name) VALUES('Sunsets');
        INSERT INTO photo_themes VALUES('photo','Sunsets',0);
        INSERT INTO theme_scores SELECT 'photo',id,0.9 FROM themes WHERE name='Sunsets';
        CREATE TABLE worker_theme_text(id INTEGER PRIMARY KEY, prompt TEXT, model TEXT, embedding BLOB);
        INSERT INTO frames(id,name,host,orientation,width,height,token,next_wake) VALUES('f','Hall','host','portrait',10,20,'token','slot');
        INSERT INTO plans(frame_id,slot,photo_id,reason) VALUES('f','slot','photo','old pick');
        INSERT INTO deliveries(frame_id,slot,pull_id,photo_id,offered_at,next_wake,confirmed,filename,expires_at,reason,width,height,orientation) VALUES
            ('f','first','one','photo','before','second',1,NULL,'expired','shown',10,20,'portrait'),
            ('f','second','two','photo','now','slot',NULL,'offer_P.jpg','later','pending',10,20,'portrait');
        INSERT INTO receipts VALUES('f','retry','second');
    ")?;
    migrate(data.path())?;
    assert_eq!(db.query_row("SELECT filename FROM photos WHERE id='photo' AND available AND source='s' AND thumb='t'", [], |r| r.get::<_, String>(0))?, "copy.jpg");
    assert!(db.query_row(
        "SELECT c.cadence_unit='days' AND c.cadence=3 AND c.hourly_anchor IS NULL
             AND c.times='[\"06:00\",\"15:00\"]' AND r.cadence_unit='days' AND r.cadence=2
         FROM config c, rules r WHERE r.title='Holiday'",
        [],
        |row| row.get::<_, bool>(0),
    )?);
    assert!(db.query_row(
        "SELECT captured_at='2012-01-19T13:00:00' AND date_source IS NULL AND date_override IS NULL FROM photos WHERE id='photo'",
        [], |r| r.get::<_, bool>(0),
    )?);
    let annotation: (bool, String, String, bool) = db.query_row(
        "SELECT p.embedding IS NULL AND r.cluster_id IS NULL AND r.cat_head IS NULL,l.name,hex(r.embedding),pt.enabled FROM photos p
         JOIN regions r ON r.photo_id=p.id JOIN labels l ON l.region_id=r.id JOIN photo_themes pt ON pt.photo_id=p.id
         WHERE r.id='face'",
        [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    assert_eq!(annotation, (true, "Ana".into(), "CAFE".into(), false));
    assert!(db.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM subject_preferences)
            AND (SELECT count(*) FROM sqlite_schema WHERE name IN ('forget_unlabeled_subject','forget_relabeled_subject'))=2",
        [],
        |r| r.get::<_, bool>(0),
    )?);
    assert!(db.query_row(
        "SELECT model='manual' AND manual_model IS NULL AND NOT manual_conflict AND embedding IS NULL AND NOT background
             AND x=.1 AND y=.2 AND w=.3 AND h=.4 AND name='Mittens'
         FROM classified_regions JOIN labels ON region_id=id WHERE id='drawn'",
        [],
        |row| row.get::<_, bool>(0),
    )?);
    let stale: i64 = db.query_row("SELECT (SELECT count(*) FROM theme_scores) + (SELECT count(*) FROM plans) + (SELECT count(*) FROM sqlite_master WHERE name IN ('worker_theme_text','worker_stats','worker_mount','paths','sessions'))", [], |r| r.get(0))?;
    assert_eq!(stale, 0);
    let offers_preserved: bool = db.query_row(
        "SELECT f.smart_enhance=0 AND d.smart_enhance=0 AND d.filename='offer_P.jpg'
             AND d.confirmed IS NULL AND shown.smart_enhance=0 AND shown.confirmed=1
         FROM frames f JOIN receipts r ON r.frame_id=f.id
         JOIN deliveries d ON d.frame_id=f.id AND d.slot=r.slot
         JOIN deliveries shown ON shown.frame_id=f.id AND shown.slot='first'
         WHERE f.token='token' AND r.pull_id='retry'",
        [],
        |r| r.get(0),
    )?;
    assert!(offers_preserved);
    // A routine deployment after this one must not trigger another full reindex.
    db.execute(
        "INSERT INTO theme_scores SELECT 'photo',id,0.75 FROM themes WHERE name='Sunsets'",
        [],
    )?;
    migrate(data.path())?;
    assert_eq!(
        db.query_row("SELECT score FROM theme_scores", [], |r| r.get::<_, f64>(0))?,
        0.75
    );
    Ok(())
}

#[test]
fn removing_file_dates_keeps_camera_dates_corrections_and_picks() -> Test {
    let data = tempfile::tempdir()?;
    migrate(data.path())?;
    let db = Connection::open(data.path().join("stillroom.sqlite3"))?;
    db.execute_batch(
        "DELETE FROM migrations WHERE migration LIKE '%clear_file_dates';
         INSERT INTO photos(id,width,height,source,thumb,captured_at,date_source,date_override) VALUES
             ('copy',10,20,'s','t','2025-03-04','file',NULL),
             ('edited',10,20,'s','t','2025-03-04','file','2010-01-02'),
             ('original',10,20,'s','t','2025-03-04','camera',NULL);
         INSERT INTO frames(id,name,host,orientation,width,height,token,next_wake)
             VALUES('f','Hall','host','portrait',10,20,'token','next');
         INSERT INTO plans(frame_id,slot,photo_id,reason) VALUES('f','next','copy','chosen');",
    )?;
    migrate(data.path())?;
    let dates: String = db.query_row(
        "SELECT json_group_object(id,json_array(captured_at,date_source,date_override)) FROM photos",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&dates)?,
        json!({
            "copy": [null, null, null],
            "edited": [null, null, "2010-01-02"],
            "original": ["2025-03-04", "camera", null],
        })
    );
    assert_eq!(
        db.query_row("SELECT photo_id FROM plans", [], |row| row
            .get::<_, String>(0))?,
        "copy"
    );
    Ok(())
}

#[test]
fn background_upgrade_removes_only_ineligible_labels_and_their_dependent_plans() -> Test {
    let data = tempfile::tempdir()?;
    migrate(data.path())?;
    let db = Connection::open(data.path().join("stillroom.sqlite3"))?;
    db.execute_batch(
        "DELETE FROM migrations WHERE migration LIKE '%background_people';
         DROP VIEW classified_regions;
         INSERT INTO photos(id,width,height,source,thumb) VALUES ('a',100,100,'',''),('b',100,100,'','');
         INSERT INTO regions(id,photo_id,kind,x,y,w,h,model) VALUES
             ('lead','a','person',0,0,.4,.4,'yunet23:v3'),
             ('far','a','person',.8,.1,.05,.05,'yunet23-sface21:v1'),
             ('body','a','person',.5,.1,.05,.2,'yolox22-person:v3'),
             ('solo','b','person',.8,.1,.05,.05,'yunet23-sface21:v1');
         INSERT INTO labels VALUES('lead','Rose'),('far','Alex'),('body','Fern'),('solo','Alex');
         INSERT INTO frames(id,name,host,orientation,width,height,token,next_wake)
             SELECT id,id,'host','portrait',10,20,id,'next' FROM photos;
         INSERT INTO plans(frame_id,slot,photo_id,reason) SELECT id,'next',id,'Alex' FROM photos;",
    )?;
    migrate(data.path())?;
    let labels: String = db.query_row(
        "SELECT json_group_object(region_id,name) FROM labels",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&labels)?,
        json!({"lead":"Rose","solo":"Alex"})
    );
    let remaining: String =
        db.query_row("SELECT group_concat(photo_id) FROM plans", [], |row| {
            row.get(0)
        })?;
    assert_eq!(remaining, "b");
    Ok(())
}

#[test]
fn redundant_body_upgrade_keeps_reviews_and_invalidates_future_plans_once() -> Test {
    let data = tempfile::tempdir()?;
    migrate(data.path())?;
    let db = Connection::open(data.path().join("stillroom.sqlite3"))?;
    let upgrade = "DELETE FROM migrations WHERE migration LIKE '%remove_redundant_bodies'";
    db.execute(upgrade, [])?;
    db.execute_batch(
        "INSERT INTO photos(id,width,height,source,thumb,model,excluded)
         SELECT column1,100,100,'s','t','ready',column1='excluded'
         FROM (VALUES ('face'),('aligned'),('confirmed'),('rejected'),('pinned'),('split'),
                      ('drawing'),('excluded'),('overlap'),('background'));
         INSERT INTO regions(id,photo_id,kind,x,y,w,h,model)
         SELECT 'worker:'||id,id,'person',.2,.1,.3,.7,'yolox22-person:v3' FROM photos;
         INSERT INTO regions(id,photo_id,kind,x,y,w,h,model)
         SELECT id,id,'person',.15,.1,.2,.2,'yunet23:v4' FROM photos;
         UPDATE regions SET model='yunet23-sface21:v1',embedding=zeroblob(512) WHERE id='aligned';
         UPDATE regions SET model='manual' WHERE id='drawing';
         UPDATE regions SET x=.09 WHERE id='overlap';
         UPDATE regions SET x=.25,w=.04,h=.04 WHERE id='background';
         INSERT INTO regions(id,photo_id,kind,x,y,w,h,model)
             VALUES('lead','background','person',.6,.1,.3,.3,'yunet23:v4');
         UPDATE regions SET cluster_id='manual:merge:pin' WHERE id='worker:pinned';
         INSERT INTO labels VALUES('worker:confirmed','Ana'),('drawing','Rose');
         INSERT INTO rejections VALUES('worker:rejected','Ana');
         INSERT INTO subject_separations VALUES('worker:split','apart',0),('aligned','apart',1);
         INSERT INTO frames(id,name,host,orientation,width,height,token,next_wake)
             VALUES('f','Hall','host','portrait',10,20,'token','next');",
    )?;
    let plan =
        "INSERT INTO plans(frame_id,slot,photo_id,reason) VALUES('f','next','face','chosen')";
    let state = || {
        db.query_row(
            "SELECT library_revision,(SELECT count(*) FROM plans) FROM config",
            [],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )
    };
    let region_ids = |sql| db.query_row(sql, [], |row| row.get::<_, String>(0));
    let all_regions = "SELECT group_concat(id ORDER BY id) FROM regions";
    let survivors = region_ids(
        "SELECT group_concat(id ORDER BY id) FROM regions
         WHERE id NOT IN ('worker:face','worker:aligned')",
    )?;
    db.execute(plan, [])?;
    let (before, _) = state()?;
    migrate(data.path())?;
    assert_eq!(region_ids(all_regions)?, survivors);
    assert_eq!(state()?, (before + 1, 0));

    // A catalog with no redundant bodies must keep its plans and revision.
    db.execute(upgrade, [])?;
    db.execute(plan, [])?;
    migrate(data.path())?;
    assert_eq!(state()?, (before + 1, 1));
    Ok(())
}

#[test]
fn cat_face_upgrade_reopens_enclosed_faces_once_without_dropping_pending_work() -> Test {
    let data = tempfile::tempdir()?;
    migrate(data.path())?;
    let db = Connection::open(data.path().join("stillroom.sqlite3"))?;
    db.execute_batch(
        "UPDATE migrations SET migration='2026_12_17_000000_recheck_faces_inside_cats'
             WHERE migration LIKE '%verify_enclosed_faces';
         CREATE TABLE worker_cat_faces(photo_id TEXT PRIMARY KEY REFERENCES photos(id) ON DELETE CASCADE);
         INSERT INTO photos(id,width,height,source,thumb,model,excluded)
         SELECT column1,100,100,'s','t','ready',column1='excluded'
         FROM (VALUES ('complete'),('excluded'),('drawn'),('overlap'),('pending'));
         INSERT INTO worker_cat_faces VALUES ('pending');
         INSERT INTO regions(id,photo_id,kind,x,y,w,h,model)
         SELECT 'worker:cat:'||id,id,'cat',.1,.1,.8,.8,'yolox22-pet-small-9dd4c91:v1' FROM photos;
         INSERT INTO regions(id,photo_id,kind,x,y,w,h,model)
         SELECT 'worker:face:'||id,id,'person',.4,.4,.2,.2,'yunet23:v4' FROM photos WHERE id!='pending';
         UPDATE regions SET model='yunet23-sface21:v1' WHERE id='worker:face:complete';
         UPDATE regions SET model='manual' WHERE id='worker:face:drawn';
         UPDATE regions SET x=.75 WHERE id='worker:face:overlap';",
    )?;
    let queued = || {
        db.query_row(
            "SELECT group_concat(photo_id ORDER BY photo_id) FROM worker_cat_faces",
            [],
            |row| row.get::<_, String>(0),
        )
    };
    migrate(data.path())?;
    assert_eq!(queued()?, "complete,excluded,pending");
    db.execute("DELETE FROM worker_cat_faces WHERE photo_id='complete'", [])?;
    migrate(data.path())?;
    assert_eq!(queued()?, "excluded,pending");
    Ok(())
}

#[test]
fn lan_dashboard_works_without_a_session_and_shares_the_worker_catalog() -> Test {
    let temp = tempfile::tempdir()?;
    let data = temp.path();
    migrate(data)?;
    // Bind only to a random loopback port. Drop the probe immediately before starting the server.
    let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
    let backend = format!("http://127.0.0.1:{port}");
    let _server = Server(
        binary(data)
            .env("APP_URL", ORIGIN)
            .env("SERVER_HOST", "127.0.0.1")
            .env("SERVER_PORT", port.to_string())
            .stdout(Stdio::null())
            .spawn()?,
    );
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(3)))
        .build()
        .into();
    let until = Instant::now() + Duration::from_secs(15);
    while !agent
        .get(format!("{backend}/up"))
        .call()
        .is_ok_and(|r| r.status().is_success())
    {
        assert!(Instant::now() < until, "server failed to start");
        thread::sleep(Duration::from_millis(50));
    }

    let db = Connection::open(data.join("stillroom.sqlite3"))?;
    let count = || db.query_row("SELECT count(*) FROM jobs", [], |row| row.get::<_, i64>(0));
    while count()? == 0 {
        assert!(Instant::now() < until, "startup did not enqueue analysis");
        thread::sleep(Duration::from_millis(50));
    }

    // A module missed by the asset route breaks the entire dashboard at import time.
    for entry in std::fs::read_dir("dist")? {
        let path = entry?.path();
        if path.extension().is_none_or(|ext| ext != "js") {
            continue;
        }
        let name = path
            .file_name()
            .ok_or("missing module name")?
            .to_string_lossy();
        let mut module = agent
            .get(format!("{backend}/static/{name}"))
            .header("host", HOST)
            .call()?;
        assert_eq!(module.status(), 200, "{name}");
        assert_eq!(module.headers()["content-type"], "text/javascript");
        assert_eq!(
            module.headers()["cross-origin-resource-policy"],
            "same-origin"
        );
        assert_eq!(module.body_mut().read_to_vec()?, std::fs::read(path)?);
    }

    let state = agent
        .get(format!("{backend}/api/state"))
        .header("host", HOST)
        .call()?;
    assert_eq!(state.status(), 200);
    assert!(!state.headers().contains_key("set-cookie"));
    let initial: serde_json::Value = state.into_body().read_json()?;
    assert_eq!(initial["library_revision"], 0);
    let other_site = agent
        .get(format!("{backend}/api/state"))
        .header("host", HOST)
        .header("origin", "https://elsewhere.invalid")
        .call()?;
    assert!(
        !other_site
            .headers()
            .contains_key("access-control-allow-origin"),
        "an unrelated website must not be able to read the catalog"
    );
    let action = || {
        agent
            .post(format!("{backend}/api/action"))
            .header("host", HOST)
    };
    let edit = json!({"op":"theme_save","name":"Clouds","description":"Cloudy skies"});
    assert_eq!(
        agent
            .get(format!("{backend}/"))
            .header("host", "elsewhere.invalid")
            .call()?
            .status(),
        400
    );
    let upload = || {
        agent
            .post(format!("{backend}/api/photos"))
            .header("host", HOST)
    };
    assert_eq!(upload().send(&b"invalid"[..])?.status(), 403);
    assert_eq!(
        upload().header("origin", ORIGIN).send_json(&edit)?.status(),
        415
    );
    assert_eq!(action().send_json(&edit)?.status(), 403);
    assert_eq!(
        action()
            .header("origin", &backend)
            .send_json(&edit)?
            .status(),
        403
    );
    assert_eq!(
        action()
            .header("origin", ORIGIN)
            .header("content-type", "text/plain")
            .send(edit.to_string().as_bytes())?
            .status(),
        415
    );
    assert_eq!(
        agent
            .get(format!(
                "{backend}/eink_pull?device_id=frame&pull_id=unknown"
            ))
            .header("host", HOST)
            .call()?
            .status(),
        401
    );
    assert_eq!(
        action().header("origin", ORIGIN).send_json(&edit)?.status(),
        200
    );
    assert_eq!(count()?, 1, "startup and theme edits must coalesce");
    let edited: i64 = db.query_row("SELECT library_revision FROM config", [], |r| r.get(0))?;

    // Exercise the real subprocess boundary without installing models. First fail, then let
    // a fresh official worker reclaim the delayed job and acknowledge it successfully.
    let work = || {
        binary(data)
            .args(["queue:work", "--max-jobs=1", "--stop-when-empty"])
            .env("PATH", data)
            .output()
    };
    let python = data.join("python3");
    std::os::unix::fs::symlink("/usr/bin/false", &python)?;
    work()?;
    let attempts: i64 = db.query_row(
        "SELECT attempts FROM jobs WHERE reserved_at IS NULL",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(
        attempts, 1,
        "index failure must release for retry, not acknowledge"
    );
    db.execute("UPDATE jobs SET available_at=created_at", [])?;
    std::fs::remove_file(&python)?;
    std::os::unix::fs::symlink("/usr/bin/true", python)?;
    let restarted = work()?;
    assert!(
        restarted.status.success(),
        "{}",
        String::from_utf8_lossy(&restarted.stderr)
    );
    assert_eq!(
        count()?,
        0,
        "successful subprocess must acknowledge the job"
    );
    // A reconnect must see the completed theme pass even with no photos pending.
    let stream = agent
        .get(format!("{backend}/api/updates"))
        .header("host", HOST)
        .call()?
        .into_body();
    let mut lines = BufReader::new(stream.into_reader()).lines();
    assert_eq!(lines.next().transpose()?.as_deref(), Some("event: update"));
    let payload = lines.next().ok_or("missing update")??;
    let update: serde_json::Value = serde_json::from_str(payload.trim_start_matches("data: "))?;
    assert_eq!(update["library"], edited + 1);
    assert!(
        update["today"]
            .as_str()
            .is_some_and(|day| day.parse::<jiff::civil::Date>().is_ok())
    );
    assert!(update["pending"].is_null());
    verify_theme_dispatch(&agent, &backend, &db)?;
    verify_image_origin(&agent, &backend, &db)?;

    // A drawn label can contradict a name suggestion computed by an active pass.
    db.execute("UPDATE jobs SET reserved_at=created_at", [])?;
    let active = count()?;
    let region = json!({"op":"region_add", "photo_id":"one", "kind":"person", "name":"Ana",
                        "x":0.1, "y":0.1, "w":0.5, "h":0.5});
    let response = action().header("origin", ORIGIN).send_json(region)?;
    assert_eq!(response.status(), 200);
    assert_eq!(count()?, active + 1);
    Ok(())
}

fn verify_image_origin(agent: &ureq::Agent, backend: &str, db: &Connection) -> Test {
    db.execute(
        "INSERT INTO photos(id,width,height,source,thumb) VALUES('one',10,20,'s','t')",
        [],
    )?;
    db.execute("INSERT INTO frames(id,name,host,orientation,width,height,token,next_wake) VALUES('canvas','Hall','192.168.1.8','portrait',160,240,'token',?)", [format!("{:.0}", jiff::Timestamp::now())])?;
    let probe = agent
        .head(format!(
            "{backend}/eink_pull?device_id=canvas&pull_id=probe"
        ))
        .header("host", HOST)
        .header("X-Access-Token", "token")
        .call()?;
    assert_eq!(probe.status(), 405);
    assert_eq!(
        db.query_row("SELECT count(*) FROM receipts", [], |r| r.get::<_, i64>(0))?,
        0
    );
    let offer: serde_json::Value = agent
        .get(format!(
            "{backend}/eink_pull?device_id=canvas&pull_id=first"
        ))
        .header("host", HOST)
        .header("X-Access-Token", "token")
        .call()?
        .into_body()
        .read_json()?;
    let url = url::Url::parse(
        offer["data"]["image_url"]
            .as_str()
            .ok_or("no image offer")?,
    )?;
    assert_eq!(url.origin().ascii_serialization(), ORIGIN);
    assert!(url.path().starts_with("/eink_images/"));
    Ok(())
}

fn verify_theme_dispatch(agent: &ureq::Agent, backend: &str, db: &Connection) -> Test {
    let save = |description: &str, id: Option<i64>| {
        let mut command = json!({"op":"theme_save", "name":"Coast", "description":description});
        if let Some(id) = id {
            command["id"] = json!(id);
        }
        agent
            .post(format!("{backend}/api/action"))
            .header("host", HOST)
            .header("origin", ORIGIN)
            .send_json(command)
    };
    let pending = || {
        db.query_row(
            "SELECT count(*) FROM jobs WHERE reserved_at IS NULL",
            [],
            |r| r.get::<_, i64>(0),
        )
    };
    assert!(save("", None)?.status().is_client_error());
    assert_eq!(pending()?, 0, "invalid edits should not enqueue work");
    assert!(save("Sand", None)?.status().is_success());
    assert_eq!(pending()?, 1);
    let id: i64 = db.query_row("SELECT id FROM themes WHERE name='Coast'", [], |r| r.get(0))?;
    // The active pass may already have encoded 'Sand'. One follow-up must see the latest prompt.
    db.execute("UPDATE jobs SET reserved_at=created_at", [])?;
    assert!(save("Sand and waves", Some(id))?.status().is_success());
    assert!(save("Cliffs and waves", Some(id))?.status().is_success());
    assert_eq!(pending()?, 1, "edits must coalesce into one unclaimed pass");
    Ok(())
}
