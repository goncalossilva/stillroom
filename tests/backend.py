"""Black-box Stillroom tests: python3 tests/backend.py [-v].

Uses built dashboard assets, temporary SQLite catalogs, and loopback only.
Set STILLROOM_BIN to an absolute path to test a different local build.
"""

import http.client
import json
import os
import shlex
import socket
import sqlite3
import subprocess
import tempfile
import time
import unittest
from contextlib import closing, contextmanager
from datetime import date
from pathlib import Path
from urllib.parse import urlsplit

ROOT = Path(__file__).resolve().parents[1]
HOST = "stillroom.example"
ORIGIN = f"https://{HOST}"
LOOPBACK = "127.0.0.1"


class BackendTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        dotenv = ROOT / ".env"
        if dotenv.is_symlink() or dotenv.exists():
            raise RuntimeError("Run in a checkout without .env so the executable cannot load private settings")
        cls.binary = Path(os.environ.get("STILLROOM_BIN", ROOT / "stillroom"))
        if not cls.binary.is_absolute() or not cls.binary.is_file() or not os.access(cls.binary, os.X_OK):
            raise RuntimeError(f"STILLROOM_BIN must be an absolute path to an executable: {cls.binary}")

    def setUp(self):
        self.data = Path(self.enterContext(tempfile.TemporaryDirectory(prefix="stillroom-test-"))).resolve()
        self.env = {"PATH": os.defpath, "HOME": str(self.data), "TMPDIR": str(self.data),
                    "DATA_DIR": str(self.data), "APP_ENV": "production"}
        self.migrate()
        self.db = self.enterContext(closing(sqlite3.connect(
            f"{(self.data / 'stillroom.sqlite3').as_uri()}?mode=rw", uri=True, isolation_level=None
        )))
        self.db.execute("PRAGMA foreign_keys=ON")
        self.assertEqual(self.value("PRAGMA journal_mode"), "wal")

    def command(self, *args, **env):
        result = subprocess.run([self.binary, *args], cwd=ROOT, env=self.env | env,
                                capture_output=True, text=True, timeout=30)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def migrate(self):
        self.command("migrate", "--force")

    def row(self, sql):
        row = self.db.execute(sql).fetchone()
        self.assertIsNotNone(row, sql)
        return row

    def value(self, sql):
        return self.row(sql)[0]

    def reopen_migration(self, suffix):
        self.assertEqual(self.db.execute("DELETE FROM migrations WHERE migration LIKE ?", (f"%_{suffix}",)).rowcount, 1)

    def test_legacy_catalog_keeps_photos_reviews_and_offers(self):
        self.db.executescript("""
            DELETE FROM migrations WHERE migration LIKE '2026_%';
            DROP TRIGGER forget_unlabeled_subject;
            DROP TRIGGER forget_relabeled_subject;
            DROP INDEX labels_by_name;
            DROP TABLE subject_preferences;
            DROP VIEW classified_regions;
            DROP TRIGGER invalidate_crop;
            DROP TRIGGER invalidate_suggestion;
            DROP TRIGGER notify_import_date;
        """)
        for table, columns in {
            "photos": "date_source date_override filename", "config": "cadence_unit hourly_anchor",
            "rules": "cadence_unit", "regions": "cluster_id cat_head manual_model manual_conflict",
            "frames": "version snapshot smart_enhance", "deliveries": "crop immediate smart_enhance",
        }.items():
            for column in columns.split():
                self.db.execute(f"ALTER TABLE {table} DROP COLUMN {column}")
        self.db.executescript("""
            UPDATE config SET cadence=3,times='["06:00","15:00"]';
            INSERT INTO rules(title,kind,start,frame_ids,names,themes,priority,cadence)
              VALUES('Holiday','annual','06-24','[]','[]','[]',1,2);
            CREATE TABLE paths(path TEXT PRIMARY KEY,photo_id TEXT REFERENCES photos(id));
            CREATE TABLE worker_mount(slot INTEGER PRIMARY KEY,identity TEXT);
            CREATE TABLE worker_stats(path TEXT PRIMARY KEY,size INTEGER,mtime INTEGER,ctime INTEGER,inode INTEGER);
            CREATE TABLE sessions(id TEXT PRIMARY KEY,payload TEXT);
            CREATE TABLE worker_theme_text(id INTEGER PRIMARY KEY,prompt TEXT,model TEXT,embedding BLOB);
            INSERT INTO sessions VALUES('old-session','old-data');
            INSERT INTO photos(id,captured_at,width,height,source,thumb,embedding,model)
              VALUES('photo','2012-01-19T13:00:00',10,20,'s','t',x'0000803f','siglip2-so400m-int8:catalog-v1');
            INSERT INTO paths VALUES('kitten.jpg','photo'),('album/trips/copy.jpg','photo');
            INSERT INTO worker_stats VALUES('kitten.jpg',42,1,2,3);
            INSERT INTO regions(id,photo_id,kind,x,y,w,h,embedding,model) VALUES
              ('face','photo','person',0,0,1,1,x'cafe','sface'),('drawn','photo','cat',.1,.2,.3,.4,NULL,'manual');
            INSERT INTO labels VALUES('face','Ana'),('drawn','Mittens');
            INSERT INTO themes(name) VALUES('Sunsets');
            INSERT INTO photo_themes VALUES('photo','Sunsets',0);
            INSERT INTO theme_scores SELECT 'photo',id,0.9 FROM themes WHERE name='Sunsets';
            INSERT INTO frames(id,name,host,orientation,width,height,token,next_wake)
              VALUES('f','Hall','offline.invalid','portrait',10,20,'token','slot');
            INSERT INTO plans(frame_id,slot,photo_id,reason) VALUES('f','slot','photo','old pick');
            INSERT INTO deliveries(frame_id,slot,pull_id,photo_id,offered_at,next_wake,confirmed,filename,expires_at,reason,width,height,orientation) VALUES
              ('f','first','one','photo','before','second',1,NULL,'expired','shown',10,20,'portrait'),
              ('f','second','two','photo','now','slot',NULL,'offer_P.jpg','later','pending',10,20,'portrait');
            INSERT INTO receipts VALUES('f','retry','second');
        """)
        self.migrate()
        self.assertEqual(self.row("""SELECT filename,captured_at,date_source,date_override,available,source,thumb,embedding,model FROM photos"""),
                         ("copy.jpg", "2012-01-19T13:00:00", None, None, 1, "s", "t", None, "siglip2-so400m-int8:catalog-v1"))
        self.assertEqual(self.row("""SELECT c.cadence_unit,c.cadence,c.hourly_anchor,c.times,r.cadence_unit,r.cadence
                                     FROM config c CROSS JOIN rules r WHERE r.title='Holiday'"""),
                         ("days", 3, None, '["06:00","15:00"]', "days", 2))
        self.assertEqual(self.row("""SELECT cluster_id,cat_head,labels.name,hex(embedding),enabled FROM regions
                                     JOIN labels ON region_id=id JOIN photo_themes USING (photo_id) WHERE id='face'"""),
                         (None, None, "Ana", "CAFE", 0))
        self.assertEqual(self.row("""SELECT model,manual_model,manual_conflict,embedding,background,x,y,w,h,name
                                     FROM classified_regions JOIN labels ON region_id=id WHERE id='drawn'"""),
                         ("manual", None, 0, None, 0, .1, .2, .3, .4, "Mittens"))
        self.assertEqual(self.value("SELECT count(*) FROM subject_preferences"), 0)
        self.assertEqual(self.value("SELECT count(*) FROM sqlite_schema WHERE name IN ('forget_unlabeled_subject','forget_relabeled_subject')"), 2)
        self.assertEqual(self.value("""SELECT (SELECT count(*) FROM theme_scores) + (SELECT count(*) FROM plans) +
            count(*) FROM sqlite_schema WHERE name IN ('paths','sessions','worker_mount','worker_stats','worker_theme_text')"""), 0)
        self.assertEqual(self.row("""SELECT f.smart_enhance,d.smart_enhance,d.filename,d.confirmed,shown.smart_enhance,shown.confirmed
            FROM frames f JOIN receipts r ON r.frame_id=f.id JOIN deliveries d ON d.frame_id=f.id AND d.slot=r.slot
            JOIN deliveries shown ON shown.frame_id=f.id AND shown.slot='first' WHERE f.token='token' AND r.pull_id='retry'"""),
                         (0, 0, "offer_P.jpg", None, 0, 1))
        self.db.execute("INSERT INTO theme_scores SELECT 'photo',id,0.75 FROM themes WHERE name='Sunsets'")
        self.migrate()
        self.assertEqual(self.value("SELECT score FROM theme_scores"), .75)
        self.assertEqual(self.db.execute("PRAGMA foreign_key_check").fetchall(), [])

    def test_file_dates_keep_manual_camera_dates_and_plans(self):
        self.reopen_migration("clear_file_dates")
        self.db.executescript("""
            INSERT INTO photos(id,width,height,source,thumb,captured_at,date_source,date_override) VALUES
              ('copy',10,20,'s','t','2025-03-04','file',NULL),
              ('edited',10,20,'s','t','2025-03-04','file','2010-01-02'),
              ('original',10,20,'s','t','2025-03-04','camera',NULL);
            INSERT INTO frames(id,name,host,orientation,width,height,token,next_wake)
              VALUES('f','Hall','offline.invalid','portrait',10,20,'token','next');
            INSERT INTO plans(frame_id,slot,photo_id,reason) VALUES('f','next','copy','chosen');
        """)
        self.migrate()
        self.assertEqual(self.db.execute("SELECT id,captured_at,date_source,date_override FROM photos ORDER BY id").fetchall(), [
            ("copy", None, None, None), ("edited", None, None, "2010-01-02"), ("original", "2025-03-04", "camera", None),
        ])
        self.assertEqual(self.value("SELECT photo_id FROM plans"), "copy")

    def test_background_people_only_remove_ineligible_labels_and_picks(self):
        self.reopen_migration("background_people")
        self.db.executescript("""
            DROP VIEW classified_regions;
            INSERT INTO photos(id,width,height,source,thumb) VALUES ('a',100,100,'',''),('b',100,100,'','');
            INSERT INTO regions(id,photo_id,kind,x,y,w,h,model) VALUES
              ('lead','a','person',0,0,.4,.4,'yunet23:v3'), ('far','a','person',.8,.1,.05,.05,'yunet23-sface21:v1'),
              ('body','a','person',.5,.1,.05,.2,'yolox22-person:v3'), ('solo','b','person',.8,.1,.05,.05,'yunet23-sface21:v1');
            INSERT INTO labels VALUES('lead','Rose'),('far','Alex'),('body','Fern'),('solo','Alex');
            INSERT INTO frames(id,name,host,orientation,width,height,token,next_wake)
              SELECT id,id,'offline.invalid','portrait',10,20,id,'next' FROM photos;
            INSERT INTO plans(frame_id,slot,photo_id,reason) SELECT id,'next',id,'Alex' FROM photos;
        """)
        self.migrate()
        self.assertEqual(dict(self.db.execute("SELECT region_id,name FROM labels")), {"lead": "Rose", "solo": "Alex"})
        self.assertEqual(self.db.execute("SELECT photo_id FROM plans").fetchall(), [("b",)])

    def test_redundant_bodies_keep_reviews_and_invalidate_once(self):
        self.reopen_migration("remove_redundant_bodies")
        self.db.executescript("""
            INSERT INTO photos(id,width,height,source,thumb,model,excluded)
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
            INSERT INTO regions(id,photo_id,kind,x,y,w,h,model) VALUES('lead','background','person',.6,.1,.3,.3,'yunet23:v4');
            UPDATE regions SET cluster_id='manual:merge:pin' WHERE id='worker:pinned';
            INSERT INTO labels VALUES('worker:confirmed','Ana'),('drawing','Rose');
            INSERT INTO rejections VALUES('worker:rejected','Ana');
            INSERT INTO subject_separations VALUES('worker:split','apart',0),('aligned','apart',1);
            INSERT INTO frames(id,name,host,orientation,width,height,token,next_wake)
              VALUES('f','Hall','offline.invalid','portrait',10,20,'token','next');
        """)
        plan = "INSERT INTO plans(frame_id,slot,photo_id,reason) VALUES('f','next','face','chosen')"
        state = "SELECT library_revision,(SELECT count(*) FROM plans) FROM config"
        regions = "SELECT id FROM regions ORDER BY id"
        survivors = [row for row in self.db.execute(regions) if row[0] not in {"worker:face", "worker:aligned"}]
        self.db.execute(plan)
        before, _ = self.row(state)
        self.migrate()
        self.assertEqual(self.db.execute(regions).fetchall(), survivors)
        self.assertEqual(self.row(state), (before + 1, 0))
        self.reopen_migration("remove_redundant_bodies")
        self.db.execute(plan)
        self.migrate()
        self.assertEqual(self.row(state), (before + 1, 1))

    def test_enclosed_face_upgrade_keeps_pending_work_and_does_not_repeat(self):
        self.db.executescript("""
            UPDATE migrations SET migration='2026_12_17_000000_recheck_faces_inside_cats'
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
            UPDATE regions SET x=.75 WHERE id='worker:face:overlap';
        """)
        query = "SELECT photo_id FROM worker_cat_faces ORDER BY photo_id"
        self.migrate()
        self.assertEqual(self.db.execute(query).fetchall(), [("complete",), ("excluded",), ("pending",)])
        self.db.execute("DELETE FROM worker_cat_faces WHERE photo_id='complete'")
        self.migrate()
        self.assertEqual(self.db.execute(query).fetchall(), [("excluded",), ("pending",)])

    def test_dashboard_queue_and_emulated_frame(self):
        with socket.socket() as probe:
            probe.bind((LOOPBACK, 0))
            self.port = probe.getsockname()[1]
        log = self.data / "server.log"
        with log.open("wb") as output, subprocess.Popen(
            [self.binary, "serve"], cwd=ROOT, stdout=output, stderr=subprocess.STDOUT,
            env=self.env | {"APP_URL": ORIGIN, "SERVER_HOST": LOOPBACK, "SERVER_PORT": str(self.port)},
        ) as server:
            try:
                self.wait_for_dashboard(server, log)
                self.check_dashboard()
                self.check_queue()
                self.check_frame()
            finally:
                if server.poll() is None:
                    server.kill()

    def wait_for_dashboard(self, server, log):
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline and server.poll() is None:
            try:
                with self.request("/up") as response:
                    if response.status == 200 and self.value("SELECT count(*) FROM jobs") == 1:
                        return
            except OSError:
                pass
            time.sleep(.025)
        self.fail(f"dashboard did not start and enqueue analysis:\n{log.read_text(errors='replace')}")

    @contextmanager
    def request(self, path, *, method="GET", body=None, host=HOST, headers=None):
        # Never route through a proxy or follow a redirect from the emulated frame.
        with closing(http.client.HTTPConnection(LOOPBACK, self.port, timeout=5)) as conn:
            conn.request(method, path, body=body, headers={"Host": host} | (headers or {}))
            with conn.getresponse() as response:
                yield response

    def action(self, command, *, origin=ORIGIN, mime="application/json"):
        headers = {"Content-Type": mime}
        if origin is not None:
            headers["Origin"] = origin
        return self.request("/api/action", method="POST", body=json.dumps(command), headers=headers)

    def check_dashboard(self):
        assets = sorted((ROOT / "dist").glob("*.js"))
        self.assertTrue(assets, "build dashboard assets before running the backend suite")
        for module in assets:
            with self.subTest(asset=module.name), self.request(f"/static/{module.name}") as response:
                self.assertEqual(response.status, 200)
                self.assertEqual(response.getheader("Content-Type"), "text/javascript")
                self.assertEqual(response.getheader("Cross-Origin-Resource-Policy"), "same-origin")
                self.assertEqual(response.read(), module.read_bytes())
        with self.request("/api/state") as response:
            self.assertEqual(response.status, 200)
            self.assertIsNone(response.getheader("Set-Cookie"))
            self.assertEqual(json.load(response)["library_revision"], 0)
        with self.request("/api/state", headers={"Origin": "https://elsewhere.invalid"}) as response:
            self.assertIsNone(response.getheader("Access-Control-Allow-Origin"))
        with self.request("/", host="elsewhere.invalid") as response:
            self.assertEqual(response.status, 400)
        with self.request("/api/photos", method="POST", body=b"invalid") as response:
            self.assertEqual(response.status, 403)
        with self.request("/api/photos", method="POST", body=b"{}", headers={
            "Origin": ORIGIN, "Content-Type": "application/json",
        }) as response:
            self.assertEqual(response.status, 415)
        edit = {"op": "theme_save", "name": "Clouds", "description": "Cloudy skies"}
        for origin, mime, status in [(None, "application/json", 403), (f"http://{LOOPBACK}:{self.port}", "application/json", 403),
                                     (ORIGIN, "text/plain", 415), (ORIGIN, "application/json", 200)]:
            with self.subTest(origin=origin, mime=mime), self.action(edit, origin=origin, mime=mime) as response:
                self.assertEqual(response.status, status)
        with self.request("/eink_pull?device_id=frame&pull_id=unknown") as response:
            self.assertEqual(response.status, 401)

    def check_queue(self):
        count = "SELECT count(*) FROM jobs"
        self.assertEqual(self.value(count), 1, "startup and edits must coalesce")
        edited = self.value("SELECT library_revision FROM config")
        # Execute the shipped queue worker; only its Python child is a fixture. The
        # private PATH cannot find the actual indexer, even if the fixture is absent.
        python = self.data / "python3"
        work = ("queue:work", "--max-jobs=1", "--stop-when-empty")
        for code in (1, 0):
            python.write_text(
                "#!/bin/sh\n"
                '[ "$#" = 2 ] && [ "$1" = -m ] && [ "$2" = worker.index ] || exit 98\n'
                f'[ "$DATA_DIR" = {shlex.quote(str(self.data))} ] || exit 99\n'
                f'printf \'%s\\n\' {code} > "$DATA_DIR/indexer-result"\nexit {code}\n'
            )
            python.chmod(0o700)
            self.command(*work, PATH=str(self.data))
            self.assertEqual((self.data / "indexer-result").read_text(), f"{code}\n")
            if code:
                self.assertEqual(self.row("SELECT attempts,reserved_at,available_at>created_at FROM jobs"), (1, None, 1))
                self.assertEqual(self.value("SELECT library_revision FROM config"), edited)
                self.db.execute("UPDATE jobs SET available_at=created_at")
        self.assertEqual(self.value(count), 0, "successful subprocess must acknowledge the job")
        with self.request("/api/updates") as response:
            self.assertEqual(response.status, 200)
            self.assertEqual(response.readline().rstrip(), b"event: update")
            payload = response.readline()
            self.assertTrue(payload.startswith(b"data: "), payload)
            update = json.loads(payload.removeprefix(b"data: "))
            self.assertEqual(update["library"], edited + 1)
            date.fromisoformat(update["today"])
            self.assertIsNone(update["pending"])

        edit = {"op": "theme_save", "name": "Coast"}
        pending = count + " WHERE reserved_at IS NULL"
        with self.action(edit | {"description": ""}) as response:
            self.assertIn(response.status, range(400, 500))
        self.assertEqual(self.value(pending), 0)
        with self.action(edit | {"description": "Sand"}) as response:
            self.assertEqual(response.status, 200)
        self.assertEqual(self.value(pending), 1)
        theme = self.value("SELECT id FROM themes WHERE name='Coast'")
        self.db.execute("UPDATE jobs SET reserved_at=created_at")
        for description in ("Sand and waves", "Cliffs and waves"):
            with self.action(edit | {"id": theme, "description": description}) as response:
                self.assertEqual(response.status, 200)
        self.assertEqual(self.value(pending), 1, "active work must get one follow-up")

    def check_frame(self):
        self.db.executescript("""
            INSERT INTO photos(id,width,height,source,thumb) VALUES('one',10,20,'s','t');
            INSERT INTO frames(id,name,host,orientation,width,height,token,next_wake)
              VALUES('canvas','Hall','offline.invalid','portrait',160,240,'fixture-token','2000-01-01T04:00:00Z');
        """)
        headers = {"X-Access-Token": "fixture-token"}
        path = "/eink_pull?device_id=canvas&pull_id="
        with self.request(path + "probe", method="HEAD", headers=headers) as response:
            self.assertEqual(response.status, 405)
        self.assertEqual(self.value("SELECT count(*) FROM receipts"), 0)
        with self.request(path + "first", headers=headers) as response:
            self.assertEqual(response.status, 200)
            offer = json.load(response)
        self.assertEqual(offer["type"], "SHOW")
        url = urlsplit(offer["data"]["image_url"])
        self.assertEqual(f"{url.scheme}://{url.netloc}", ORIGIN)
        self.assertTrue(url.path.startswith("/eink_images/"), url.path)

        # A drawing can contradict an active pass's name suggestion.
        self.db.execute("UPDATE jobs SET reserved_at=created_at")
        active = self.value("SELECT count(*) FROM jobs")
        region = {"op": "region_add", "photo_id": "one", "kind": "person", "name": "Ana",
                  "x": .1, "y": .1, "w": .5, "h": .5}
        with self.action(region) as response:
            self.assertEqual(response.status, 200)
        self.assertEqual(self.value("SELECT count(*) FROM jobs"), active + 1)


if __name__ == "__main__":
    unittest.main()
