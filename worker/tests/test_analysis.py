import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from contextlib import closing
from pathlib import Path
from unittest.mock import Mock, patch

import numpy as np
from PIL import Image, ImageOps

from worker import models
from worker.dates import PhotoDate, filename_date
from worker.index import (
    analyze_photos,
    candidate,
    cleanup_cat_boxes,
    cluster_subjects,
    extend_regions,
    find_cat_heads,
    recover_dates,
    recover_faces,
    replace_regions,
    run,
    score_themes,
    suggestions,
    worker_tables,
)
from worker.inference import (
    BODY_MODEL,
    CAT_MODEL,
    FACE_ONLY_MODEL,
    PERSON_MODEL,
    VECTOR_DTYPE,
    Analyzer,
    Region,
    Vector,
    theme_score,
)
from worker.library import import_upload
from worker.subjects import Group, identity_groups
from worker.tests.support import FIXTURES, test_catalog

# Service scoring cutoffs in src/selection.rs.
THEME_FLOOR = 0.65
NEAR_DUPLICATE = 0.92


class ReviewTest(unittest.TestCase):
    def test_names_require_two_independent_confirmations_and_no_near_tie(self) -> None:
        vector = np.array([1.0, 0.0], dtype="<f4")
        gallery = [("a", "Ana", vector), ("a", "ana", vector)]
        self.assertIsNone(candidate(gallery, CAT_MODEL, "c", vector))
        gallery.append(("b", "ana", vector))
        self.assertIsNone(candidate(gallery, CAT_MODEL, "a", vector))
        self.assertEqual(candidate(gallery, CAT_MODEL, "c", vector), "Ana")
        gallery.append(("d", "Second", vector))
        self.assertIsNone(candidate(gallery, CAT_MODEL, "c", vector))
        self.assertIsNone(
            candidate([("a", "Ána", vector), ("b", "ána", vector)], CAT_MODEL, "c", vector)
        )

    def test_background_faces_are_not_identity_evidence(self) -> None:
        db = self.enterContext(closing(sqlite3.connect(":memory:")))
        test_catalog(db)
        # A and B have equally small faces but no larger neighbor. C would join
        # their group; D would get a merge recommendation (cosine ~0.57).
        vectors = np.zeros((4, 128), dtype="<f4")
        vectors[:, 0] = 1
        vectors[3, :2] = np.cos(np.deg2rad(55)), np.sin(np.deg2rad(55))
        with db:
            db.executemany(
                "INSERT INTO photos(id,width,height,source,thumb) VALUES(?,200,100,'','')",
                [(pid,) for pid in "abcd"],
            )
            db.executemany(
                """INSERT INTO regions(id,photo_id,kind,x,y,w,h,model,embedding)
                   VALUES(?,?,'person',0,0,.04,.04,?,?)""",
                [
                    (pid, pid, PERSON_MODEL, v.tobytes())
                    for pid, v in zip("abcd", vectors, strict=True)
                ],
            )
            db.execute(
                """INSERT INTO regions(id,photo_id,kind,x,y,w,h,model)
                   SELECT id||'-neighbor',id,'person',.4,.4,.2,.2,?
                   FROM photos WHERE id IN ('c','d')""",
                (FACE_ONLY_MODEL,),
            )
        cluster_subjects(db)
        groups = dict(db.execute("SELECT id,cluster_id FROM regions WHERE cluster_id IS NOT NULL"))
        self.assertEqual(set(groups), {"a", "b"})
        self.assertEqual(groups["a"], groups["b"])
        self.assertIsNone(db.execute("SELECT 1 FROM subject_matches").fetchone())

        with db:
            db.execute("INSERT INTO labels VALUES('a','Rose'),('c','Rose')")
        pending = "SELECT id FROM regions WHERE suggested_name IS NOT NULL"
        suggestions(db)
        self.assertEqual(db.execute(pending).fetchall(), [])  # C cannot serve as second anchor.
        with db:
            db.execute("UPDATE labels SET region_id='b' WHERE region_id='c'")
        suggestions(db)
        self.assertEqual(db.execute(pending).fetchall(), [])  # C and D cannot be suggested.

    def test_cat_pair_is_review_only_and_never_uses_a_same_photo_neighbor(self) -> None:
        db = self.enterContext(closing(sqlite3.connect(":memory:")))
        test_catalog(db)
        vectors = np.zeros((3, 512), dtype="<f4")
        angles = np.deg2rad([0, -55, 58])
        vectors[:, 0], vectors[:, 1] = np.cos(angles), np.sin(angles)
        with db:
            db.executemany(
                "INSERT INTO photos(id,width,height,source,thumb) VALUES(?,200,100,'','')",
                [(pid,) for pid in "12"],
            )
            db.executemany(
                """INSERT INTO regions(id,photo_id,kind,x,y,w,h,model,embedding)
                   VALUES(?,?,'cat',0,0,1,1,?,?)""",
                [
                    (rid, pid, CAT_MODEL, vector.tobytes())
                    for rid, pid, vector in zip("abc", "112", vectors, strict=True)
                ],
            )
        cluster_subjects(db)
        self.assertEqual(
            dict(db.execute("SELECT region_id,pair FROM subject_matches")), {"a": 1, "c": 1}
        )
        self.assertIsNone(
            db.execute("SELECT 1 FROM regions WHERE cluster_id IS NOT NULL").fetchone()
        )

    def test_reanalysis_preserves_reviewed_regions_and_rejections(self) -> None:
        db = sqlite3.connect(":memory:")
        self.addCleanup(db.close)
        test_catalog(db)
        vector = np.array([1.0, 0.0], dtype="<f4")
        ids = []
        for pid in ("1", "2", "3", "4"):
            db.execute(
                "INSERT INTO photos(id,width,height,source,thumb) VALUES(?,200,100,'','')", (pid,)
            )
            replace_regions(
                db, pid, [Region("person", (0.25, 0.25, 0.5, 0.5), PERSON_MODEL, vector)]
            )
            rid = db.execute("SELECT id FROM regions WHERE photo_id=?", (pid,)).fetchone()[0]
            ids.append(rid)
        db.executemany("INSERT INTO labels VALUES(?, ?)", [(ids[0], "Family"), (ids[1], "family")])
        db.execute("UPDATE regions SET cluster_id='manual:split' WHERE id=?", (ids[3],))
        db.commit()
        suggestions(db)
        self.assertEqual(
            db.execute("SELECT suggested_name FROM regions WHERE id=?", (ids[2],)).fetchone(),
            ("Family",),
        )
        self.assertEqual(
            db.execute("SELECT suggested_name FROM regions WHERE id=?", (ids[3],)).fetchone(),
            (None,),
        )
        db.execute("INSERT INTO rejections VALUES(?, 'FAMILY')", (ids[2],))
        db.commit()
        suggestions(db)
        self.assertEqual(
            db.execute("SELECT suggested_name FROM regions WHERE id=?", (ids[2],)).fetchone(),
            (None,),
        )
        for pid in ("1", "2", "3", "4"):
            replace_regions(db, pid, [])
        self.assertEqual(db.execute("SELECT count(*) FROM regions").fetchone(), (4,))
        self.assertEqual(
            db.execute("SELECT cluster_id FROM regions WHERE id=?", (ids[3],)).fetchone(),
            ("manual:split",),
        )
        self.assertEqual(db.execute("SELECT count(*) FROM labels").fetchone(), (2,))
        self.assertEqual(db.execute("SELECT count(*) FROM rejections").fetchone(), (1,))

        # The deployment migration clears old semantic vectors but retains the prior model.
        new_embedding = np.array([0.0, 1.0], dtype="<f4").tobytes()
        analysis = Mock(spec=Analyzer, version="test-semantic-v2")
        analysis.image_vector.return_value = np.frombuffer(new_embedding, "<f4")
        analysis.regions.side_effect = AssertionError("redundant region detection")
        db.execute("UPDATE photos SET model=?,embedding=?", (analysis.version, new_embedding))
        db.execute(
            "UPDATE photos SET model=?,embedding=NULL,source=? WHERE id='1'",
            ("siglip2-so400m-int8:catalog-v1", str(FIXTURES / "astronaut.jpg")),
        )
        manual_tags = [("Christmas", 1), ("Easter", 0)]
        db.executemany("INSERT INTO photo_themes VALUES('1',?,?)", manual_tags)

        self.assertEqual(analyze_photos(db, analysis), 1)
        self.assertEqual(
            db.execute("SELECT model,embedding FROM photos WHERE id='1'").fetchone(),
            (analysis.version, new_embedding),
        )
        self.assertEqual(
            db.execute(
                """SELECT r.id,l.name,r.model,r.embedding FROM regions r
                   JOIN labels l ON l.region_id=r.id WHERE r.photo_id='1'"""
            ).fetchall(),
            [(ids[0], "Family", PERSON_MODEL, vector.tobytes())],
        )
        self.assertEqual(
            db.execute(
                "SELECT name,enabled FROM photo_themes WHERE photo_id='1' ORDER BY name"
            ).fetchall(),
            manual_tags,
        )

    def test_one_shared_match_cannot_bridge_two_groups(self) -> None:
        db = self.enterContext(closing(sqlite3.connect(":memory:")))
        test_catalog(db)
        with db:
            db.executemany(
                "INSERT INTO photos(id,width,height,source,thumb) VALUES(?,200,100,'','')",
                [(pid,) for pid in "123456"],
            )
            angles = np.deg2rad([0, -44.5, 0, -35, 0, 0, 0])
            vectors = np.zeros((len(angles), 128), dtype="<f4")
            vectors[:, 0], vectors[:, 1] = np.cos(angles), np.sin(angles)
            vectors[2, :3] = 0.71, 0.23, np.sqrt(1 - 0.71**2 - 0.23**2)
            db.executemany(
                """INSERT INTO regions(id,photo_id,kind,x,y,w,h,model,embedding,cluster_id)
                   VALUES(?,?,'person',0,0,1,1,?,?,?)""",
                [
                    (rid, pid, PERSON_MODEL, vector.tobytes(), cluster)
                    for rid, pid, vector, cluster in zip(
                        "abcdefg",
                        "1231456",
                        vectors,
                        (None, None, "auto:stale", None, "manual:split", None, None),
                        strict=True,
                    )
                ],
            )
            db.execute("UPDATE regions SET suggested_name='Pending' WHERE id='f'")
            db.execute("INSERT INTO labels VALUES('g','Family')")
        # A and B seed at ~0.713. A also matches C, but B doesn't, so C can only
        # be proposed for review (cosine ~0.57 to the mean of A and B).
        cluster_subjects(db)
        sql = "SELECT id,cluster_id,suggested_name FROM regions ORDER BY id"
        rows = db.execute(sql).fetchall()
        group = rows[0][1]
        self.assertIsNotNone(group)
        self.assertTrue(group.startswith("auto:"))
        self.assertEqual(
            rows,
            [
                ("a", group, None),
                ("b", group, None),
                ("c", None, None),
                ("d", None, None),
                ("e", "manual:split", None),
                ("f", None, "Pending"),
                ("g", None, None),
            ],
        )
        self.assertEqual(
            db.execute(
                "SELECT region_id,group_size FROM subject_matches ORDER BY region_id"
            ).fetchall(),
            [("a", 2), ("b", 2), ("c", 1)],
        )
        self.assertEqual(db.execute("SELECT * FROM labels").fetchall(), [("g", "Family")])
        cluster_subjects(db)
        self.assertEqual(db.execute(sql).fetchall(), rows)

    def test_expansion_requires_two_core_matches_and_respects_review(self) -> None:
        db = self.enterContext(closing(sqlite3.connect(":memory:")))
        test_catalog(db)
        with db:
            # a/b form the core. c matches b at ~0.588. d matches a and c but not b;
            # c cannot recruit it. e ties with c in the same photo, so neither joins.
            db.executemany(
                "INSERT INTO photos(id,width,height,source,thumb) VALUES(?,200,100,'','')",
                [(pid,) for pid in "1234"],
            )
            vectors = np.zeros((5, 128), dtype="<f4")
            angles = np.deg2rad([0, -8, 46, 0, 46])
            vectors[:, 0], vectors[:, 1] = np.cos(angles), np.sin(angles)
            vectors[3, :3] = 0.62, 0.27, 0.737
            db.executemany(
                """INSERT INTO regions(id,photo_id,kind,x,y,w,h,model,embedding)
                   VALUES(?,?,'person',0,0,1,1,?,?)""",
                [
                    (rid, photo, PERSON_MODEL, vector.tobytes())
                    for rid, photo, vector in zip("abcde", "12343", vectors, strict=True)
                ],
            )
        cluster_subjects(db)
        query = "SELECT id,cluster_id FROM regions ORDER BY id"
        groups = dict(db.execute(query))
        self.assertIsNotNone(groups["a"])
        self.assertIsNone(groups["c"])
        self.assertIsNone(groups["e"])
        self.assertNotEqual(groups["a"], groups["d"])
        pair = dict(db.execute("SELECT region_id,pair FROM subject_matches"))
        self.assertFalse("c" in pair and "e" in pair)
        with db:
            db.execute("DELETE FROM regions WHERE id='e'")
        cluster_subjects(db)
        groups = dict(db.execute(query))
        self.assertEqual(groups["a"], groups["c"])
        self.assertIsNone(groups["d"])
        count = "SELECT count(*),count(DISTINCT pair) FROM subject_matches"
        self.assertEqual(db.execute(count).fetchone(), (4, 1))
        with db:
            db.execute("INSERT INTO subject_separations SELECT id,'apart',id='d' FROM regions")
            db.execute("""UPDATE regions SET embedding=(SELECT embedding FROM regions WHERE id='a')
                          WHERE id='d'""")
        cluster_subjects(db)
        self.assertIsNone(dict(db.execute(query))["d"])
        self.assertEqual(db.execute("SELECT count(*) FROM subject_matches").fetchone(), (0,))
        with db:
            db.execute("INSERT INTO labels VALUES('a','Rose'),('b','Rose')")
        suggestions(db)
        labels = dict(db.execute("SELECT id,suggested_name FROM regions"))
        self.assertEqual(labels["c"], "Rose")
        self.assertIsNone(labels["d"])  # Prior separation still vetoes two supporting photos.


class ConcurrentEditsTest(unittest.TestCase):
    def setUp(self) -> None:
        self.data = Path(self.enterContext(tempfile.TemporaryDirectory()))
        catalog = self.data / "stillroom.sqlite3"
        self.db = self.enterContext(closing(sqlite3.connect(catalog)))
        self.writer = self.enterContext(closing(sqlite3.connect(catalog)))
        self.writer.execute("PRAGMA foreign_keys=ON")
        test_catalog(self.db)
        self.vector = np.array([1.0, 0.0], dtype=VECTOR_DTYPE)
        self.analysis = Mock(spec=Analyzer, version="test-model")
        self.analysis.recognize_drawing.return_value = (None, False)
        for pid in ("a", "b", "c"):
            source = self.data / f"{pid}.jpg"
            shutil.copyfile(FIXTURES / "astronaut.jpg", source)
            self.db.execute(
                "INSERT INTO photos(id,width,height,source,thumb) VALUES(?,200,100,?,'')",
                (pid, str(source)),
            )
        self.db.commit()

    def delete_two_photos(self) -> None:
        with self.writer:
            self.writer.execute("DELETE FROM theme_scores WHERE photo_id IN ('a','b')")
            self.writer.execute("DELETE FROM photos WHERE id='a'")
            self.writer.execute(
                """UPDATE photos SET available=0,source='',embedding=NULL,model=''
                   WHERE id='b'"""
            )
        for pid in ("a", "b"):
            (self.data / f"{pid}.jpg").unlink()

    def test_analysis_survives_deletion_during_embedding_and_before_source_read(self) -> None:
        def embed(jpeg: bytes) -> Vector:
            self.assertTrue(jpeg.startswith(b"\xff\xd8"))
            if self.analysis.image_vector.call_count == 1:
                self.delete_two_photos()
            return self.vector

        self.analysis.image_vector.side_effect = embed
        self.analysis.regions.return_value = [
            Region("person", (0.25, 0.25, 0.5, 0.5), PERSON_MODEL, self.vector)
        ]
        self.assertEqual(analyze_photos(self.db, self.analysis), 1)
        self.assertEqual(self.analysis.image_vector.call_count, 2)
        self.assertEqual(
            self.db.execute("SELECT id,embedding,model FROM photos ORDER BY id").fetchall(),
            [("b", None, ""), ("c", self.vector.tobytes(), self.analysis.version)],
        )
        self.assertEqual(self.db.execute("SELECT photo_id FROM regions").fetchall(), [("c",)])

    def test_upgrade_recovers_dates_once_without_reanalysis_or_overwriting_metadata(self) -> None:
        with self.db:
            self.db.execute("DELETE FROM themes")
            self.db.execute("UPDATE photos SET filename='IMG_20150102_123456.jpg'")
            self.db.execute("UPDATE photos SET date_override='2001-02-03' WHERE id='a'")
            self.db.execute("UPDATE photos SET captured_at='1998-06-07' WHERE id='b'")
            self.db.execute("UPDATE photos SET filename='IMG_9324.jpg' WHERE id='c'")
        worker_tables(self.db)
        with self.db:
            self.db.execute(
                "UPDATE photos SET model=?,embedding=?",
                (self.analysis.version, self.vector.tobytes()),
            )
        with patch("worker.index.Analyzer", return_value=self.analysis), patch("builtins.print"):
            run(self.data)
            with patch("worker.index.filename_date", side_effect=AssertionError("repeated")):
                run(self.data)
        self.analysis.image_vector.assert_not_called()
        self.analysis.regions.assert_not_called()
        self.assertEqual(
            self.db.execute(
                "SELECT id,captured_at,date_source,date_override FROM photos ORDER BY id"
            ).fetchall(),
            [
                ("a", "2015-01-02T12:34:56", "filename", "2001-02-03"),
                ("b", "1998-06-07", None, None),
                ("c", None, None, None),
            ],
        )

    def test_date_recovery_yields_to_a_concurrent_reupload_or_delete(self) -> None:
        with self.db:
            self.db.execute("UPDATE photos SET filename='PXL_20200102_001234567.NIGHT.jpg'")
        worker_tables(self.db)

        def parse(name: str) -> PhotoDate:
            if scan.call_count == 1:
                with self.writer:
                    self.writer.execute("UPDATE photos SET available=0,filename=NULL WHERE id='a'")
                    self.writer.execute("""UPDATE photos SET captured_at='1999-01-02',
                        date_source='camera' WHERE id='b'""")
            return filename_date(name)

        with patch("worker.index.filename_date", side_effect=parse) as scan:
            recover_dates(self.db)
        self.assertEqual(
            self.db.execute("SELECT id,captured_at,date_source FROM photos ORDER BY id").fetchall(),
            [("a", None, None), ("b", "1999-01-02", "camera"), ("c", "2020-01-02", "filename_day")],
        )

    def test_cat_recovery_resumes_without_replacing_people_or_repeating_misses(self) -> None:
        with self.db:
            self.db.execute("DELETE FROM themes")
            self.db.execute(
                "UPDATE photos SET model=?,embedding=?",
                (self.analysis.version, self.vector.tobytes()),
            )
            self.db.execute("UPDATE photos SET excluded=1 WHERE id='b'")
            self.db.execute("""INSERT INTO regions(id,photo_id,kind,x,y,w,h,model) VALUES
                ('worker:face','b','person',0,0,.2,.3,'yunet23:v3'),
                ('known','c','cat',.1,.2,.4,.5,'manual')""")
            self.db.execute("INSERT INTO subject_separations VALUES('worker:face','apart',1)")
            self.db.execute("INSERT INTO labels VALUES('known','Fern')")
        cats = [Region("cat", (x, 0.1, 0.3, 0.4), CAT_MODEL) for x in (0.1, 0.6)]
        self.analysis.regions.side_effect = [[], InterruptedError, cats]
        with patch("worker.index.Analyzer", return_value=self.analysis), patch("builtins.print"):
            run(self.data)
            self.analysis.regions.assert_called_once()  # Only a is included and lacks a cat.
            with self.writer:
                self.writer.execute("UPDATE photos SET excluded=0 WHERE id='b'")
            with self.assertRaises(InterruptedError):
                run(self.data)
            run(self.data)
            run(self.data)
        self.assertEqual(self.analysis.regions.call_count, 3)
        self.assertTrue(
            all(call.kwargs["cats_only"] for call in self.analysis.regions.call_args_list)
        )
        self.analysis.image_vector.assert_not_called()
        self.assertEqual(
            self.db.execute(
                "SELECT photo_id,x FROM regions WHERE kind='cat' ORDER BY photo_id,x"
            ).fetchall(),
            [("b", 0.1), ("b", 0.6), ("c", 0.1)],
        )
        self.assertEqual(self.db.execute("SELECT * FROM labels").fetchall(), [("known", "Fern")])
        self.assertEqual(
            self.db.execute("SELECT * FROM subject_separations").fetchall(),
            [("worker:face", "apart", 1)],
        )

    def add_saved_cats(self) -> bytes:
        embedding = np.eye(1, 512, dtype=VECTOR_DTYPE).tobytes()
        with self.db:
            self.db.execute("DELETE FROM themes")
            self.db.execute(
                "UPDATE photos SET model=?,embedding=?",
                (self.analysis.version, self.vector.tobytes()),
            )
            self.db.execute(
                """INSERT INTO regions(id,photo_id,kind,x,y,w,h,model,embedding)
                   SELECT 'worker:body:'||id,id,'cat',.1,.2,.8,.4,?,? FROM photos
                   UNION ALL
                   SELECT 'worker:head:'||id,id,'cat',.45,.24,.45,.36,?,NULL FROM photos""",
                (CAT_MODEL, embedding, CAT_MODEL),
            )
        return embedding

    def test_upgrade_cleans_saved_cats_once_without_reanalysis(self) -> None:
        embedding = self.add_saved_cats()
        with self.db:
            self.db.execute("UPDATE photos SET excluded=1 WHERE id='b'")
            self.db.execute("""INSERT INTO regions(id,photo_id,kind,x,y,w,h,model) VALUES
                ('drawn','a','cat',.45,.24,.45,.36,'manual'),
                ('face','a','person',.45,.24,.45,.36,'manual')""")
            self.db.execute("""INSERT INTO labels VALUES
                ('worker:body:a','Fern'),('worker:head:c','Fern'),('drawn','Ash')""")
        with (
            patch("worker.index.Analyzer", return_value=self.analysis),
            patch("worker.index.CatHeadFinder.locate", return_value=None) as locate,
            patch("builtins.print"),
        ):
            run(self.data)
            self.assertEqual(
                self.db.execute("SELECT id FROM regions WHERE id GLOB 'worker:head:*'").fetchall(),
                [("worker:head:b",)],
            )
            with self.writer:
                self.writer.execute("UPDATE photos SET excluded=0 WHERE id='b'")
            run(self.data)
            with patch("worker.index.cleanup_photo_cats", side_effect=AssertionError("repeated")):
                run(self.data)
        self.analysis.regions.assert_not_called()
        self.analysis.image_vector.assert_not_called()
        self.assertEqual(locate.call_count, 2)  # Only b and c are now lone cats.
        self.assertEqual(
            [rid for (rid,) in self.db.execute("SELECT id FROM regions ORDER BY id")],
            ["drawn", "face", "worker:body:a", "worker:body:b", "worker:body:c"],
        )
        self.assertEqual(
            self.db.execute("""SELECT id,x,y,w,h,embedding,name FROM regions
                JOIN labels ON region_id=id ORDER BY id""").fetchall(),
            [
                ("drawn", 0.45, 0.24, 0.45, 0.36, None, "Ash"),
                ("worker:body:a", 0.1, 0.2, 0.8, 0.4, embedding, "Fern"),
            ],
        )
        # C's body did not inherit the head's confirmation. It can group normally with B.
        groups = dict(
            self.db.execute("SELECT photo_id,cluster_id FROM regions WHERE photo_id!='a'")
        )
        self.assertIsNotNone(groups["b"])
        self.assertEqual(groups["b"], groups["c"])

    def test_cat_cleanup_discards_only_reviews_on_removed_boxes(self) -> None:
        self.add_saved_cats()
        worker_tables(self.db)
        with self.writer:
            # Even reviews made after the snapshot must not change which crop wins.
            self.writer.execute("""INSERT INTO labels VALUES
                ('worker:head:a','Fern'),('worker:body:a','Ash')""")
            self.writer.execute("""INSERT INTO rejections VALUES
                ('worker:head:b','Rose'),('worker:body:b','Ivy')""")
            self.writer.execute(
                "UPDATE regions SET cluster_id='manual:split:kept' WHERE id='worker:body:b'"
            )
            self.writer.execute("""INSERT INTO subject_separations VALUES
                ('worker:head:c','apart',0),('worker:body:b','apart',0),('worker:body:c','apart',1)""")
            self.writer.execute("""INSERT INTO subject_matches VALUES
                ('worker:body:c',1,1),('worker:head:b',1,1)""")
        cleanup_cat_boxes(self.db)
        self.assertEqual(
            self.db.execute("SELECT id,cluster_id FROM regions ORDER BY id").fetchall(),
            [
                ("worker:body:a", None),
                ("worker:body:b", "manual:split:kept"),
                ("worker:body:c", None),
            ],
        )
        self.assertEqual(
            self.db.execute("SELECT * FROM labels").fetchall(), [("worker:body:a", "Ash")]
        )
        self.assertEqual(
            self.db.execute("SELECT * FROM rejections").fetchall(), [("worker:body:b", "Ivy")]
        )
        self.assertEqual(
            self.db.execute("SELECT * FROM subject_separations ORDER BY region_id").fetchall(),
            [("worker:body:b", "apart", 0), ("worker:body:c", "apart", 1)],
        )
        self.assertIsNone(self.db.execute("SELECT 1 FROM subject_matches").fetchone())

    def test_cat_framing_upgrade_retries_misses_and_small_heads_once(self) -> None:
        with self.db:
            self.db.execute("UPDATE photos SET excluded=id='c'")
            self.db.execute(
                """INSERT INTO regions(id,photo_id,kind,x,y,w,h,model,cat_head)
                   SELECT id,id,'cat',.1,.1,.8,.7,?,
                       CASE WHEN id='b' THEN '[0.5,0.4,0.1,0.2]' ELSE 'null' END FROM photos""",
                (CAT_MODEL,),
            )
        worker_tables(self.db)
        head = (0.4, 0.2, 0.3, 0.6)
        with patch(
            "worker.index.CatHeadFinder.locate", side_effect=[None, InterruptedError, head, head]
        ) as scan:
            with self.assertRaises(InterruptedError):
                find_cat_heads(self.db)
            worker_tables(self.db)
            find_cat_heads(self.db)
            self.assertEqual(scan.call_count, 3)
            self.assertEqual(scan.call_args.kwargs["previous"], (0.5, 0.4, 0.1, 0.2))
            with self.writer:
                self.writer.execute("UPDATE photos SET excluded=0 WHERE id='c'")
            find_cat_heads(self.db)
            worker_tables(self.db)
            find_cat_heads(self.db)
        self.assertEqual(scan.call_count, 4)
        self.assertEqual(
            self.db.execute("SELECT id,cat_head FROM regions ORDER BY id").fetchall(),
            [("a", "null"), ("b", "[0.4, 0.2, 0.3, 0.6]"), ("c", "[0.4, 0.2, 0.3, 0.6]")],
        )

    def test_cat_framing_keeps_reviews_and_does_not_repeat_misses_or_race_an_edit(self) -> None:
        worker_tables(self.db)
        blob = self.vector.tobytes()
        with self.db:
            self.db.execute(
                """INSERT INTO regions(id,photo_id,kind,x,y,w,h,model,embedding)
                   SELECT id,id,'cat',.1,.1,.8,.7,?,? FROM photos""",
                (CAT_MODEL, blob),
            )
            self.db.execute("INSERT INTO labels VALUES('a','Fern')")

        def locate(*_args: object, **_options: object) -> tuple[float, ...] | None:
            if scan.call_count == 1:
                return (0.6, 0.2, 0.2, 0.2)
            if scan.call_count == 3:
                with self.writer:
                    self.writer.execute("""INSERT INTO regions(id,photo_id,kind,x,y,w,h,model)
                        VALUES('other','c','cat',0,0,.2,.3,'manual')""")
            return None

        with patch("worker.index.CatHeadFinder.locate", side_effect=locate) as scan:
            find_cat_heads(self.db)
            find_cat_heads(self.db)
        self.assertEqual(scan.call_count, 3)
        self.assertEqual(
            self.db.execute("SELECT id,cat_head FROM regions ORDER BY id").fetchall(),
            [("a", "[0.6, 0.2, 0.2, 0.2]"), ("b", "null"), ("c", None), ("other", None)],
        )
        self.assertEqual(
            self.db.execute("""SELECT x,y,w,h,model,embedding,name FROM regions
                JOIN labels ON region_id=id""").fetchone(),
            (0.1, 0.1, 0.8, 0.7, CAT_MODEL, blob, "Fern"),
        )

    def test_cat_recovery_yields_to_deletion_and_a_hand_drawn_cat(self) -> None:
        with self.db:
            self.db.execute("DELETE FROM themes")
            self.db.execute(
                "UPDATE photos SET model=?,embedding=?",
                (self.analysis.version, self.vector.tobytes()),
            )

        def detect(image: Image.Image, *, cats_only: bool) -> list[Region]:
            if self.analysis.regions.call_count == 1:
                self.delete_two_photos()
            else:
                with self.writer:
                    self.writer.execute("""INSERT INTO regions(id,photo_id,kind,x,y,w,h,model)
                        VALUES('drawn','c','cat',0,0,.3,.4,'manual')""")
            return [Region("cat", (0.1, 0.2, 0.3, 0.4), CAT_MODEL)]

        self.analysis.regions.side_effect = detect
        with patch("worker.index.Analyzer", return_value=self.analysis), patch("builtins.print"):
            run(self.data)
        self.assertEqual(self.db.execute("SELECT id FROM regions").fetchall(), [("drawn",)])

    def test_second_pass_keeps_reviews_and_only_replaces_an_unambiguous_drawing(self) -> None:
        with self.db:
            self.db.execute("UPDATE photos SET model='ready',width=1600,excluded=id='b'")
            self.db.execute("""INSERT INTO regions(id,photo_id,kind,x,y,w,h,model) VALUES
                ('drawn','a','person',.1,.1,.3,.4,'manual'),
                ('loose','b','person',.05,.05,.9,.9,'manual'),
                ('small','c','person',.8,.1,.04,.05,'yunet23:v4')""")
            self.db.execute("INSERT INTO labels VALUES('drawn','A'),('loose','B'),('small','C')")
            self.db.execute("INSERT INTO rejections VALUES('drawn','D')")
            self.db.execute("INSERT INTO subject_separations VALUES('drawn','apart',1)")
        face = Region("person", (0.12, 0.11, 0.26, 0.38), PERSON_MODEL, self.vector)
        other = Region("person", (0.6, 0.2, 0.2, 0.25), FACE_ONLY_MODEL)
        self.analysis.missed_faces.side_effect = [[face, other], [face], [face, other]]
        worker_tables(self.db)
        extend_regions(self.db, self.analysis)
        self.assertEqual(self.analysis.missed_faces.call_count, 2)
        self.assertEqual(
            self.db.execute(
                "SELECT model,x,y,w,h,embedding FROM regions WHERE id='drawn'"
            ).fetchone(),
            (PERSON_MODEL, *face.box, self.vector.tobytes()),
        )
        self.assertEqual(self.db.execute("SELECT * FROM rejections").fetchall(), [("drawn", "D")])
        self.assertEqual(
            self.db.execute("SELECT * FROM subject_separations").fetchall(), [("drawn", "apart", 1)]
        )
        with self.writer:
            self.writer.execute("UPDATE photos SET excluded=0 WHERE id='b'")
        extend_regions(self.db, self.analysis)
        worker_tables(self.db)
        extend_regions(self.db, self.analysis)
        self.assertEqual(self.analysis.missed_faces.call_count, 3)
        self.assertEqual(
            self.db.execute(
                "SELECT model,x,manual_conflict FROM regions WHERE id='loose'"
            ).fetchone(),
            ("manual", 0.05, 1),
        )
        # C's new face would have demoted a confirmed neighbor to background.
        self.assertEqual(
            dict(self.db.execute("SELECT photo_id,count(*) FROM regions GROUP BY photo_id")),
            {"a": 2, "b": 1, "c": 1},
        )
        self.assertEqual(
            dict(
                self.db.execute(
                    "SELECT id,name FROM classified_regions JOIN labels ON id=region_id "
                    "WHERE NOT background"
                )
            ),
            {"drawn": "A", "loose": "B", "small": "C"},
        )

    def test_new_drawings_supply_confirmed_evidence_once_and_yield_to_edits(self) -> None:
        worker_tables(self.db)
        vector = np.eye(1, 128, dtype=VECTOR_DTYPE)[0]
        with self.db:
            self.db.execute("UPDATE photos SET model='ready'")
            self.db.execute(
                """INSERT INTO regions(id,photo_id,kind,x,y,w,h,model,embedding)
                   SELECT id,id,'person',.2,.1,.4,.4,?,? FROM photos WHERE id!='b'""",
                (PERSON_MODEL, vector.tobytes()),
            )
            self.db.execute("""INSERT INTO regions(id,photo_id,kind,x,y,w,h,model)
                VALUES('drawn','b','person',.1,.1,.3,.4,'manual')""")
            self.db.execute("INSERT INTO labels VALUES ('a','Rose'),('drawn','Rose')")

        def edit(*_: object) -> tuple[Vector, bool]:
            with self.writer:
                self.writer.execute("UPDATE regions SET x=.25 WHERE id='drawn'")
            return vector, False

        self.analysis.recognize_drawing.side_effect = edit
        extend_regions(self.db, self.analysis)
        suggestions(self.db)
        query = "SELECT suggested_name FROM regions WHERE id='c'"
        self.assertEqual(self.db.execute(query).fetchone(), (None,))
        self.analysis.recognize_drawing.side_effect = None
        self.analysis.recognize_drawing.return_value = (vector, False)
        extend_regions(self.db, self.analysis)
        extend_regions(self.db, self.analysis)
        self.analysis.missed_faces.assert_not_called()
        self.assertEqual(self.analysis.recognize_drawing.call_count, 2)
        suggestions(self.db)
        self.assertEqual(self.db.execute(query).fetchone(), ("Rose",))
        with self.db:
            self.db.execute("UPDATE photos SET excluded=1 WHERE id='b'")
        suggestions(self.db)
        self.assertEqual(self.db.execute(query).fetchone(), (None,))

    def test_worker_retries_misses_in_place_without_reinterpreting_named_bodies(self) -> None:
        worker_tables(self.db)
        blob = self.vector.tobytes()
        with self.db:
            self.db.execute("UPDATE photos SET model=?,embedding=?", (self.analysis.version, blob))
            self.db.execute("DELETE FROM themes")
            self.db.executemany(
                """INSERT INTO regions(id,photo_id,kind,x,y,w,h,model,embedding)
                   VALUES(?,'a','person',?,.1,.15,.4,?,?)""",
                [
                    ("body", 0.1, "yolox22-person:v2", None),
                    ("weak", 0.2, PERSON_MODEL, None),
                    ("confirmed", 0.3, "yunet23:v3", None),
                    ("named-body", 0.7, "yolox22-person:v2", None),
                    ("manual", 0.4, "manual", None),
                    ("current", 0.5, BODY_MODEL, None),
                    ("embedded", 0.6, PERSON_MODEL, blob),
                ],
            )
            self.db.execute(
                "INSERT INTO labels VALUES('confirmed','Rose'),('manual','Fern'),"
                "('named-body','Ivy')"
            )
        query = "SELECT id,model,x,y,w,h,embedding FROM regions"
        before = {rid: fields for rid, *fields in self.db.execute(query)}
        hit = Region("person", (0.13, 0.1, 0.08, 0.09), PERSON_MODEL, self.vector)

        def retry(image: Image.Image, people: list[Region], *, skip: set[int]) -> list[Region]:
            self.assertEqual(
                {p.box[0]: p.model for i, p in enumerate(people) if i not in skip},
                {0.1: BODY_MODEL, 0.2: FACE_ONLY_MODEL, 0.3: FACE_ONLY_MODEL},
            )
            self.assertEqual(
                {p.box[0]: p.model for i, p in enumerate(people) if i in skip},
                {0.4: "manual", 0.5: BODY_MODEL, 0.6: PERSON_MODEL, 0.7: BODY_MODEL},
            )
            return [hit if p.box[0] in (0.1, 0.3) else p for p in people]

        self.analysis.recover_faces.side_effect = retry
        with patch("worker.index.Analyzer", return_value=self.analysis), patch("builtins.print"):
            run(self.data)
            run(self.data)
        self.analysis.recover_faces.assert_called_once()
        self.analysis.recognize_drawing.assert_called_once()  # A miss isn't retried every job.
        self.analysis.image_vector.assert_not_called()
        self.analysis.regions.assert_not_called()
        self.assertEqual(
            {rid: fields for rid, *fields in self.db.execute(query)},
            before
            | {
                "body": [PERSON_MODEL, *hit.box, blob],
                "weak": [FACE_ONLY_MODEL, *before["weak"][1:]],
                "confirmed": [PERSON_MODEL, *before["confirmed"][1:5], blob],
            },
        )
        self.assertEqual(
            dict(self.db.execute("SELECT region_id,name FROM labels")),
            {"confirmed": "Rose", "manual": "Fern", "named-body": "Ivy"},
        )

    def test_face_retry_drops_a_neighbor_label_but_preserves_manual_review(self) -> None:
        blob = self.vector.tobytes()
        with self.db:
            self.db.executemany(
                """INSERT INTO regions(id,photo_id,kind,x,y,w,h,model,embedding)
                   VALUES(?,'a','person',?,.2,?,?,?,?)""",
                [
                    ("body", 0.3, 0.1, 0.15, "yolox22-person:v2", None),
                    ("tiny", 0.1, 0.04, 0.04, PERSON_MODEL, blob),
                    ("manual", 0.6, 0.04, 0.04, "manual", None),
                ],
            )
            self.db.execute("INSERT INTO labels VALUES('tiny','Rose'),('manual','Fern')")
            self.db.execute("INSERT INTO subject_separations VALUES('tiny','apart',0)")
        hit = Region("person", (0.32, 0.2, 0.08, 0.1), PERSON_MODEL, self.vector)
        self.analysis.recover_faces.side_effect = lambda image, people, *, skip: [
            p if i in skip else hit for i, p in enumerate(people)
        ]
        recover_faces(self.db, self.analysis)
        self.assertEqual(
            dict(self.writer.execute("SELECT id,model FROM regions")),
            {"body": PERSON_MODEL, "tiny": PERSON_MODEL, "manual": "manual"},
        )
        self.assertEqual(
            self.writer.execute("SELECT * FROM labels").fetchall(), [("manual", "Fern")]
        )
        self.assertEqual(
            self.writer.execute("SELECT * FROM subject_separations").fetchall(),
            [("tiny", "apart", 0)],
        )

    def test_face_retry_reaches_later_batches_and_leaves_missing_sources_pending(self) -> None:
        source = str(FIXTURES / "astronaut.jpg")
        photos = [(f"batch-{i:02}", source) for i in range(34)]
        photos[0] = (photos[0][0], str(self.data / "missing.jpg"))
        with self.db:
            self.db.executemany(
                "INSERT INTO photos(id,width,height,source,thumb) VALUES(?,200,100,?,'')", photos
            )
            self.db.execute("""INSERT INTO regions(id,photo_id,kind,x,y,w,h,model)
                SELECT id,id,'person',0,0,1,1,'yunet23:v2' FROM photos WHERE id GLOB 'batch-*'""")
        self.analysis.recover_faces.side_effect = lambda image, people, *, skip: people
        recover_faces(self.db, self.analysis)
        self.assertEqual(self.analysis.recover_faces.call_count, 33)
        self.assertEqual(
            dict(self.db.execute("SELECT id,model FROM regions")),
            {pid: FACE_ONLY_MODEL if path == source else "yunet23:v2" for pid, path in photos},
        )
        changes = self.db.total_changes
        recover_faces(self.db, self.analysis)
        self.assertEqual(self.analysis.recover_faces.call_count, 33)
        self.assertEqual(self.db.total_changes, changes)

    def test_face_retry_discards_a_snapshot_changed_during_inference(self) -> None:
        edits = [
            "INSERT INTO labels VALUES(?, 'Rose')",
            "INSERT INTO rejections VALUES(?, 'Rose')",
            "INSERT INTO subject_separations VALUES(?, 'apart', 1)",
            "UPDATE regions SET cluster_id='manual:split:pinned' WHERE id=?",
            "UPDATE regions SET x=.25 WHERE id=?",
            "INSERT INTO regions(id,photo_id,kind,x,y,w,h,model) VALUES"
            "('manual',?,'person',.1,.1,.3,.3,'manual')",
            "UPDATE photos SET source='replacement.jpg' WHERE id=?",
            "UPDATE photos SET available=0 WHERE id=?",
        ]
        ids = [f"edit-{i}" for i in range(len(edits))]
        with self.db:
            self.db.executemany(
                "INSERT INTO photos(id,width,height,source,thumb) VALUES(?,200,100,?,'')",
                [(pid, str(FIXTURES / "astronaut.jpg")) for pid in ids],
            )
            self.db.executemany(
                """INSERT INTO regions(id,photo_id,kind,x,y,w,h,model)
                   VALUES(?,?,'person',0,0,1,1,'yolox22-person:v2')""",
                [(pid, pid) for pid in ids],
            )

        def retry(image: Image.Image, people: list[Region], *, skip: set[int]) -> list[Region]:
            i = self.analysis.recover_faces.call_count - 1
            self.assertFalse(skip)
            with self.writer:
                self.writer.execute(edits[i], (ids[i],))
            return [Region("person", (0.2, 0.1, 0.2, 0.3), PERSON_MODEL, self.vector)]

        self.analysis.recover_faces.side_effect = retry
        changes = self.db.total_changes
        recover_faces(self.db, self.analysis)
        self.assertEqual(self.analysis.recover_faces.call_count, len(edits))
        self.assertEqual(self.db.total_changes, changes)

    def test_theme_scores_do_not_return_for_photos_deleted_after_batch_read(self) -> None:
        worker_tables(self.db)
        with self.db:
            self.db.execute("DELETE FROM themes")
            self.db.execute("INSERT INTO themes(name) VALUES ('Test')")
            self.db.execute(
                "UPDATE photos SET model=?,embedding=?",
                (self.analysis.version, self.vector.tobytes()),
            )
        self.analysis.text_vector.return_value = self.vector
        with patch("worker.index.theme_score") as score:

            def score_after_delete(text: Vector, image: Vector) -> float:
                if score.call_count == 1:
                    self.delete_two_photos()
                return theme_score(text, image)

            score.side_effect = score_after_delete
            self.assertEqual(score_themes(self.db, self.analysis), 1)
        self.assertEqual(
            self.db.execute("SELECT photo_id,score FROM theme_scores").fetchall(), [("c", 1.0)]
        )

    def test_rename_during_matching_does_not_restore_the_old_name(self) -> None:
        with self.db:
            self.db.executemany(
                """INSERT INTO regions(id,photo_id,kind,x,y,w,h,model,embedding)
                   VALUES(?,?,'person',0,0,1,1,?,?)""",
                [(pid, pid, PERSON_MODEL, self.vector.tobytes()) for pid in "abc"],
            )
            self.db.execute("INSERT INTO labels VALUES('a','Rosa'),('b','Rosa')")

        def rename(*_: object) -> str:
            with self.writer:
                self.writer.execute("UPDATE labels SET name='Rosie'")
            return "Rosa"

        with patch("worker.index.candidate", side_effect=rename):
            suggestions(self.db)
        query = "SELECT suggested_name FROM regions WHERE id='c'"
        self.assertEqual(self.db.execute(query).fetchone(), (None,))
        suggestions(self.db)
        self.assertEqual(self.db.execute(query).fetchone(), ("Rosie",))

    def test_pinning_during_grouping_preserves_the_pin_and_clears_the_singleton(self) -> None:
        vector = np.zeros(128, dtype="<f4")
        vector[0] = 1
        with self.db:
            self.db.executemany(
                """INSERT INTO regions(id,photo_id,kind,x,y,w,h,model,embedding,cluster_id)
                   VALUES(?,?,'person',0,0,1,1,?,?,'auto:old')""",
                [(pid, pid, PERSON_MODEL, vector.tobytes()) for pid in "ab"],
            )

        def group_after_pin(
            vectors: Vector, singles: list[Group], floor: float, support: float
        ) -> list[Group]:
            with self.writer:
                self.writer.execute("UPDATE regions SET cluster_id='manual:split' WHERE id='a'")
            return identity_groups(vectors, singles, floor, support)

        with patch("worker.index.identity_groups", side_effect=group_after_pin):
            cluster_subjects(self.db)
        self.assertEqual(
            self.db.execute("SELECT id,cluster_id FROM regions ORDER BY id").fetchall(),
            [("a", "manual:split"), ("b", None)],
        )


class CatDetectionTest(unittest.TestCase):
    def test_one_cat_gets_one_crop_regardless_of_detection_order(self) -> None:
        analysis = Analyzer(Path("missing-models"))
        photo = Image.new("RGB", (750, 1000))
        for body, head in (
            # A horizontal cat with the head almost entirely inside the body box.
            ((0.17, 0.56, 0.75, 0.26), (0.46, 0.595, 0.46, 0.23)),
            # The ears protrude above the body. IoU is only about 0.15.
            ((0.28, 0.22, 0.36, 0.54), (0.40, 0.175, 0.21, 0.19)),
            # Near copies of equal area may come back from SQLite in a different order.
            ((0.21, 0.2, 0.5, 0.5), (0.2, 0.2, 0.5, 0.5)),
        ):
            for boxes in ((head, body), (body, head)):
                with (
                    self.subTest(boxes=boxes),
                    patch.object(analysis, "_cats", return_value=iter(boxes)),
                    patch.object(analysis, "_cat_vector", return_value=None) as encode,
                ):
                    cats = analysis.regions(photo, cats_only=True)
                    self.assertEqual(cats, [Region("cat", body, CAT_MODEL)])
                    encode.assert_called_once_with(photo, body)

    def test_overlapping_cats_keep_separate_boxes(self) -> None:
        analysis = Analyzer(Path("missing-models"))
        photo = Image.new("RGB", (640, 480))
        body = (0.1, 0.1, 0.7, 0.6)
        for boxes in (
            (body, (0.2, 0.1, 0.7, 0.6)),  # Two similarly sized cats, offset sideways.
            (body, (0.3, 0.2, 0.23, 0.4)),  # A smaller cat in front of the larger one.
            (body, (0.6, 0.2, 0.3, 0.55)),  # Overlapping silhouettes, neither contained.
            (body, (0.14, 0.15, 0.61, 0.27)),  # A wide crop inset from both ends.
            # The same head could belong to either of two overlapping bodies.
            (body, (0.25, 0.1, 0.55, 0.6), (0.45, 0.1, 0.35, 0.55)),
            # Both cats could look like parts of a single broad detection.
            (body, (0.1, 0.12, 0.4, 0.55), (0.4, 0.1, 0.4, 0.6)),
        ):
            with (
                self.subTest(boxes=boxes),
                patch.object(analysis, "_cats", return_value=iter(boxes)),
                patch.object(analysis, "_cat_vector", return_value=None),
            ):
                cats = analysis.regions(photo, cats_only=True)
                self.assertCountEqual([cat.box for cat in cats], boxes)


class ModelBoundaryTest(unittest.TestCase):
    def test_importing_worker_inference_does_not_create_telemetry_state(self) -> None:
        with tempfile.TemporaryDirectory() as home:
            subprocess.run(
                [sys.executable, "-c", "import worker.inference"],
                env={
                    **os.environ,
                    "HOME": home,
                    "XDG_CACHE_HOME": home,
                    "ORT_DISABLE_TELEMETRY": "0",
                },
                check=True,
            )
            self.assertEqual(list(Path(home).rglob(".onnxruntime")), [])

    def test_missing_model_fails_only_on_use(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            analysis = Analyzer(Path(tmp))
            for name, filename in (
                ("encoder", "embeddinggemma.litertlm"),
                ("yolox", "yolox.onnx"),
                ("rfdetr", "rfdetr.onnx"),
                ("yunet", "yunet.onnx"),
                ("sface", "sface.onnx"),
                ("pet", "pet.onnx"),
            ):
                with self.subTest(model=filename):
                    with self.assertRaises(FileNotFoundError) as raised:
                        getattr(analysis, name)
                    self.assertEqual(str(raised.exception), f"missing model file: {tmp}/{filename}")

    def test_cat_detector_rejects_non_tensor_or_non_float32_output(self) -> None:
        analysis = Analyzer(Path("missing-models"))
        image = Image.new("RGB", (128, 128))
        boxes = np.empty((1, 0, 4), dtype=np.float32)
        for labels in ({}, np.empty((1, 0, 91), dtype=np.int64)):
            with (
                self.subTest(output=type(labels)),
                patch.object(
                    analysis, "_session", return_value=Mock(run=Mock(return_value=[boxes, labels]))
                ),
                self.assertRaisesRegex(ValueError, "expected a float32 ONNX output tensor"),
            ):
                analysis.regions(image, cats_only=True)


@unittest.skipUnless(os.environ.get("STILLROOM_MODEL_SMOKE") == "1", "requires the pinned models")
class RealInferenceTest(unittest.TestCase):
    model_dir = Path(os.environ.get("STILLROOM_TEST_MODEL_DIR", str(models.MODEL_DIR)))

    def test_frame_filling_cat_and_close_up_remain_manual(self) -> None:
        analysis = Analyzer(self.model_dir)
        with Image.open(FIXTURES / "cat.jpg") as image:
            for photo in (image, image.crop((80, 67, 252, 238))):
                with self.subTest(size=photo.size):
                    (cat,) = [r for r in analysis.regions(photo) if r.kind == "cat"]
                    self.assertIsNone(cat.embedding)

    def test_occlusion_does_not_split_one_cat_into_two(self) -> None:
        analysis = Analyzer(self.model_dir)
        with Image.open(FIXTURES / "cat.jpg") as photo:
            # Obstructing the cat behind its head produces two detections.
            photo.paste("#323236", (300, 0, 405, photo.height))
            (cat,) = [r for r in analysis.regions(photo) if r.kind == "cat"]
        self.assertLess(cat.box[0], 0.2)
        self.assertGreater(cat.box[0] + cat.box[2], 0.9)

    def test_side_by_side_cats_get_separate_crops(self) -> None:
        analysis = Analyzer(self.model_dir)
        with Image.open(FIXTURES / "cat.jpg") as image:
            pair = Image.new("RGB", (2 * image.width, image.height))
            pair.paste(image)
            pair.paste(ImageOps.mirror(image), (image.width, 0))
        photo = ImageOps.expand(pair, border=32, fill="#303030")
        regions = analysis.regions(photo)
        left, right = sorted((r for r in regions if r.kind == "cat"), key=lambda r: r.box[0])
        self.assertLess(left.box[0] + left.box[2], 0.55)
        self.assertGreater(right.box[0], 0.45)
        for cat in (left, right):
            self.assertIsNotNone(cat.embedding)
        drawn = Region("cat", left.box, "manual")
        vector, conflict = analysis.recognize_drawing(photo, drawn, [right])
        self.assertFalse(conflict)
        np.testing.assert_array_equal(vector, left.embedding)

    def test_offline_analysis_scores_bilingual_themes_and_similar_scenes(self) -> None:
        duplicate = "cat-recompressed.jpg"
        cat_photos = {"cat.jpg", duplicate}
        astronaut_photos = {"astronaut.jpg"}
        portuguese_cat = "Uma fotografia de um gato."
        themes = [
            ("Cat (English)", "A photo of a cat.", cat_photos),
            ("Cat (Portuguese)", portuguese_cat, cat_photos),
            ("Astronaut (English)", "A photo of an astronaut.", astronaut_photos),
            ("Astronaut (Portuguese)", "Uma fotografia de uma astronauta.", astronaut_photos),
            # The astronaut photo has a US flag but is not a Fourth of July celebration.
            ("Fourth of July", "A Fourth of July celebration with US flags and fireworks.", set()),
            ("Passagem de Ano", "Fogo de artifício à meia-noite na passagem de ano.", set()),
        ]
        with tempfile.TemporaryDirectory() as tmp:
            data = Path(tmp)
            with closing(sqlite3.connect(data / "stillroom.sqlite3")) as db:
                test_catalog(db)
                db.execute("DELETE FROM themes")
                db.executemany(
                    "INSERT INTO themes(name,description) VALUES(?,?)",
                    [(name, prompt) for name, prompt, _ in themes],
                )
                db.commit()
                with (FIXTURES / "astronaut.jpg").open("rb") as f:
                    import_upload(db, data, f, "astronaut.jpg")
                with Image.open(FIXTURES / "cat.jpg") as image:
                    # Leave room around the whole cat so both crops qualify for recognition.
                    framed = ImageOps.expand(image, border=32, fill="#303030")
                    resized = framed.resize((528, 408), Image.Resampling.LANCZOS)
                    for name, photo, quality in (("cat.jpg", framed, 95), (duplicate, resized, 75)):
                        with tempfile.TemporaryFile(dir=data) as f:
                            photo.save(f, "JPEG", quality=quality)
                            f.flush()
                            import_upload(db, data, f, name)
                with patch("urllib.request.urlopen", side_effect=AssertionError("offline")):
                    run(data, model_dir=self.model_dir)
                    images = {
                        name: self.unit_vector(blob)
                        for name, blob in db.execute("SELECT filename,embedding FROM photos")
                    }
                    self.assertEqual(set(images), cat_photos | astronaut_photos)
                    cat = images["cat.jpg"]
                    same_scene = float(cat @ images[duplicate])
                    different_scene = float(cat @ images["astronaut.jpg"])
                    print(
                        f"EmbeddingGemma 2 scene cosine: {same_scene=:.4f}, {different_scene=:.4f}"
                    )
                    self.assertGreaterEqual(same_scene, NEAR_DUPLICATE)
                    self.assertLess(different_scene, NEAR_DUPLICATE)
                    regions = dict(
                        db.execute(
                            """SELECT r.kind,length(r.embedding) FROM regions r
                               JOIN photos p ON p.id=r.photo_id WHERE p.filename!=?""",
                            (duplicate,),
                        )
                    )
                    self.assertEqual(regions, {"cat": 512 * 4, "person": 128 * 4})
                    text = {
                        name: self.unit_vector(blob)
                        for name, blob in db.execute(
                            "SELECT name,embedding FROM themes JOIN worker_theme_text USING (id)"
                        )
                    }
                    scores = self.theme_scores(db)
                    print(f"EmbeddingGemma 2 smoke cosine scores: {scores}")
                    self.assertEqual(set(scores), {(p, t) for p in images for t, _, _ in themes})
                    for theme, _, expected_photos in themes:
                        for path, image_vector in images.items():
                            score = scores[path, theme]
                            with self.subTest(theme=theme, path=path):
                                self.assertAlmostEqual(
                                    score, float(text[theme] @ image_vector), delta=1e-5
                                )
                                if path in expected_photos:
                                    self.assertGreaterEqual(score, THEME_FLOOR)
                                else:
                                    self.assertLess(score, THEME_FLOOR)

                    db.execute(
                        "UPDATE themes SET description=? WHERE name='Passagem de Ano'",
                        (portuguese_cat,),
                    )
                    db.commit()
                    with patch.object(
                        Analyzer,
                        "image_vector",
                        side_effect=AssertionError("redundant image encoding"),
                    ):
                        run(data, model_dir=self.model_dir)
                    updated = self.theme_scores(db)
                    self.assertEqual(updated.keys(), scores.keys())
                    for path, theme in scores:
                        original_theme = "Cat (Portuguese)" if theme == "Passagem de Ano" else theme
                        expected = scores[path, original_theme]
                        with self.subTest(edited=True, theme=theme, path=path):
                            self.assertAlmostEqual(updated[path, theme], expected, delta=1e-5)

                    # Existing catalogs group cached identities without any weights.
                    db.execute("UPDATE regions SET cluster_id=NULL")
                    db.commit()
                    run(data, model_dir=data / "no-models")
                    self.assertEqual(self.theme_scores(db), updated)
                    cats = db.execute(
                        "SELECT cluster_id FROM regions WHERE kind='cat' ORDER BY id"
                    ).fetchall()
                    self.assertEqual(len(cats), 2)
                    self.assertIsNotNone(cats[0][0])
                    self.assertTrue(cats[0][0].startswith("auto:"))
                    self.assertEqual(cats[0], cats[1])

    def unit_vector(self, blob: bytes) -> Vector:
        vector = np.frombuffer(blob, VECTOR_DTYPE)
        self.assertEqual(vector.shape, (768,))
        self.assertAlmostEqual(float(np.linalg.norm(vector)), 1.0, delta=1e-4)
        return vector

    def theme_scores(self, db: sqlite3.Connection) -> dict[tuple[str, str], float]:
        return {
            (name, theme): score
            for name, theme, score in db.execute(
                """SELECT p.filename,t.name,s.score FROM theme_scores s
                   JOIN photos p ON p.id=s.photo_id JOIN themes t ON t.id=s.theme_id"""
            )
        }
