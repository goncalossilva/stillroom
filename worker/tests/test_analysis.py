import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from collections.abc import Iterable, Iterator
from contextlib import closing
from pathlib import Path
from unittest.mock import Mock, patch

import numpy as np
from PIL import Image, ImageOps

from worker import models
from worker.boxes import Box
from worker.cat_head import VerifyHead, _Hit
from worker.dates import PhotoDate, filename_date
from worker.index import (
    analyze_photos,
    candidate,
    cluster_subjects,
    extend_regions,
    find_cat_heads,
    recover_dates,
    refresh_cats,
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
        self.analysis.people.return_value = []
        self.analysis.cat_faces.return_value = {}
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
        worker_tables(self.db)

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
        face = Region("person", (0, 0, 0.2, 0.3), FACE_ONLY_MODEL)
        self.analysis.regions.side_effect = [[], InterruptedError, cats]
        self.analysis.people.side_effect = [[], [], [face]]
        with (
            patch("worker.index.Analyzer", return_value=self.analysis),
            patch("worker.index.CatHeadFinder.locate", return_value=None),
            patch("builtins.print"),
        ):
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
                """INSERT INTO regions(id,photo_id,kind,x,y,w,h,model,embedding)
                   SELECT 'worker:body:'||id,id,'cat',.1,.2,.8,.4,?,? FROM photos
                   UNION ALL
                   SELECT 'worker:head:'||id,id,'cat',.45,.24,.45,.36,?,NULL FROM photos""",
                (CAT_MODEL, embedding, CAT_MODEL),
            )
        return embedding

    def test_refresh_keeps_reproduced_cats_and_discards_duplicate_reviews(self) -> None:
        embedding = self.add_saved_cats()
        self.analysis.regions.return_value = [Region("cat", (0.1, 0.2, 0.8, 0.4), CAT_MODEL)]
        worker_tables(self.db)
        with self.db:
            self.db.execute(
                "UPDATE photos SET model=?,embedding=?,excluded=id='b'",
                (self.analysis.version, self.vector.tobytes()),
            )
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
            run(self.data)
        self.assertEqual(self.analysis.regions.call_count, 3)
        self.assertTrue(all(c.kwargs["cats_only"] for c in self.analysis.regions.call_args_list))
        self.analysis.image_vector.assert_not_called()
        self.assertEqual(locate.call_count, 3)  # Includes the cat beside drawings in a.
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
            self.writer.execute("UPDATE photos SET model='ready'")
            self.writer.execute("""UPDATE regions SET cat_head='[0.3,0.2,0.2,0.3]'
                WHERE id='worker:body:a'""")
        self.analysis.regions.return_value = [Region("cat", (0.1001, 0.2, 0.8, 0.4), CAT_MODEL)]
        refresh_cats(self.db, self.analysis)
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
        self.assertEqual(
            self.db.execute("SELECT cat_head FROM regions WHERE id='worker:body:a'").fetchone(),
            ("[0.3,0.2,0.2,0.3]",),
        )

    def test_refresh_prefers_an_exact_crop_and_does_not_repeat_face_work(self) -> None:
        worker_tables(self.db)
        cat = Region("cat", (0.1, 0.2, 0.8, 0.4), CAT_MODEL)
        near = Region("cat", (0.1001, 0.2, 0.8, 0.4), CAT_MODEL)
        face = Region("person", (0.4, 0.3, 0.1, 0.1), FACE_ONLY_MODEL)
        with self.db:
            self.db.execute("UPDATE photos SET model='ready'")
            replace_regions(self.db, "a", [cat, near, face])
            self.db.execute("INSERT INTO labels SELECT id,'Fern' FROM regions WHERE x=0.1")
            self.db.execute("INSERT INTO worker_cat_refresh VALUES('a')")
        self.analysis.regions.return_value = [cat]
        refresh_cats(self.db, self.analysis)
        extend_regions(self.db, self.analysis)
        self.analysis.cat_faces.assert_not_called()
        self.assertEqual(
            self.db.execute("""SELECT x,name FROM regions LEFT JOIN labels ON region_id=id
                ORDER BY x""").fetchall(),
            [(0.1, "Fern"), (0.4, None)],
        )

    def test_refresh_replaces_reviewed_cats_and_carries_over_only_unfinished_misses(self) -> None:
        worker_tables(self.db)
        legacy = Region("cat", (0.01, 0.02, 0.74, 0.73), CAT_MODEL, self.vector)
        face = Region("person", (0.58, 0.46, 0.13, 0.17), PERSON_MODEL, self.vector)
        fresh = Region("cat", (0.02, 0.02, 0.64, 0.73), CAT_MODEL, -self.vector)
        with self.db:
            self.db.execute("DROP TABLE worker_cat_refresh")
            self.db.execute("CREATE TABLE worker_cat_recovery(photo_id TEXT PRIMARY KEY)")
            self.db.execute("INSERT INTO worker_cat_recovery VALUES('b')")
            self.db.execute("UPDATE photos SET model='ready'")
            replace_regions(self.db, "a", [legacy, face])
            self.db.execute("INSERT INTO labels SELECT id,kind FROM regions")
            self.db.execute("UPDATE regions SET cat_head='[0.4,0.2,0.3,0.4]' WHERE kind='cat'")
        worker_tables(self.db)
        self.analysis.regions.side_effect = [[fresh], InterruptedError, []]
        with self.assertRaises(InterruptedError):
            refresh_cats(self.db, self.analysis)
        self.assertEqual(self.db.execute("SELECT * FROM worker_cat_refresh").fetchall(), [("b",)])
        for _ in range(2):
            worker_tables(self.db)
            refresh_cats(self.db, self.analysis)
        self.assertEqual(self.analysis.regions.call_count, 3)
        self.assertEqual(
            self.db.execute("""SELECT photo_id,kind,x,y,w,h,embedding,name,cat_head FROM regions
                LEFT JOIN labels ON region_id=id ORDER BY kind""").fetchall(),
            [
                ("a", "cat", *fresh.box, (-self.vector).tobytes(), None, None),
                ("a", "person", *face.box, self.vector.tobytes(), "person", None),
            ],
        )
        self.assertEqual(self.db.execute("SELECT * FROM worker_cat_faces").fetchall(), [("a",)])

    def test_refresh_defers_a_concurrent_edit_and_does_not_duplicate_a_drawing(self) -> None:
        worker_tables(self.db)
        old = Region("cat", (0.1, 0.2, 0.6, 0.6), CAT_MODEL)
        moved = Region("cat", (0.1, 0.2, 0.56, 0.6), CAT_MODEL)
        drawn = Region("cat", (0.3, 0.2, 0.5, 0.6), CAT_MODEL)
        with self.db:
            self.db.execute("UPDATE photos SET model='ready'")
            for pid in "ab":
                replace_regions(self.db, pid, [old])
                self.db.execute("INSERT INTO worker_cat_refresh VALUES(?)", (pid,))
            self.db.execute("INSERT INTO labels SELECT id,'Fern' FROM regions WHERE photo_id='b'")

        def detect(_image: Image.Image, *, cats_only: bool) -> list[Region]:
            if self.analysis.regions.call_count == 1:
                with self.writer:
                    self.writer.execute("""INSERT INTO regions(id,photo_id,kind,x,y,w,h,model)
                        VALUES('drawn','a','cat',.3,.2,.5,.6,'manual')""")
                    self.writer.execute("INSERT INTO labels VALUES('drawn','Ash')")
                return [moved, drawn]
            return []  # A completed miss retires the old automatic box, even if named.

        self.analysis.regions.side_effect = detect
        refresh_cats(self.db, self.analysis)
        self.assertEqual(self.db.execute("SELECT * FROM worker_cat_refresh").fetchall(), [("a",)])
        self.assertEqual(
            self.db.execute("SELECT x,w FROM regions WHERE model=?", (CAT_MODEL,)).fetchall(),
            [(0.1, 0.6)],
        )
        # The drawing also covers most of another newly visible cat.
        neighbor = Region("cat", (0.46, 0.2, 0.5, 0.6), CAT_MODEL)
        self.analysis.regions.side_effect = [[moved, drawn, neighbor]]
        refresh_cats(self.db, self.analysis)
        self.assertEqual(
            self.db.execute("""SELECT photo_id,model,x,y,w,h,name FROM regions
                LEFT JOIN labels ON region_id=id ORDER BY x""").fetchall(),
            [
                ("a", CAT_MODEL, *moved.box, None),
                ("a", "manual", *drawn.box, "Ash"),
                ("a", CAT_MODEL, *neighbor.box, None),
            ],
        )

    def test_cat_face_check_resumes_and_preserves_a_concurrent_review(self) -> None:
        worker_tables(self.db)
        body = Region("cat", (0.1, 0.1, 0.8, 0.7), CAT_MODEL, self.vector)
        face = Region("person", (0.5, 0.2, 0.2, 0.2), PERSON_MODEL, self.vector)
        with self.db:
            self.db.execute("DROP TABLE worker_cat_faces")  # The earlier people passes are done.
            self.db.execute("UPDATE photos SET model='ready',excluded=id='c'")
            for pid in "abc":
                replace_regions(self.db, pid, [body, face])
            self.db.execute("INSERT INTO labels SELECT id,'Fern' FROM regions WHERE kind='cat'")
            self.db.execute("UPDATE regions SET suggested_name='Sam' WHERE kind='person'")
            self.db.execute("""INSERT INTO subject_matches SELECT id,1,1 FROM regions
                WHERE kind='person' AND photo_id!='c'""")
            self.db.execute("UPDATE regions SET cat_head='null' WHERE photo_id='a'")
        worker_tables(self.db)
        self.analysis.cat_faces.side_effect = [{0: face.box}, InterruptedError]
        self.analysis.cat_face_context.return_value = ([], face.box)
        with self.assertRaises(InterruptedError):
            extend_regions(self.db, self.analysis)
        self.assertIsNone(self.db.execute("SELECT 1 FROM subject_matches").fetchone())
        self.assertEqual(
            self.db.execute("SELECT photo_id FROM worker_cat_faces ORDER BY 1").fetchall(),
            [("b",), ("c",)],
        )

        def review(*_args: object) -> dict[int, Box]:
            with self.writer:
                self.writer.execute("""INSERT INTO labels SELECT id,'Sam' FROM regions
                    WHERE photo_id='b' AND kind='person'""")
            return {0: face.box}

        self.analysis.cat_faces.side_effect = review
        extend_regions(self.db, self.analysis)
        with self.writer:
            self.writer.execute("UPDATE photos SET excluded=0 WHERE id='c'")
        self.analysis.cat_faces.side_effect = [{}]  # Unconfirmed real face in the cat box.
        for _ in range(2):
            worker_tables(self.db)
            extend_regions(self.db, self.analysis)
        self.assertEqual(self.analysis.cat_faces.call_count, 4)
        self.analysis.retry_faces.assert_not_called()
        self.analysis.people.assert_not_called()
        self.assertIsNone(self.db.execute("SELECT 1 FROM worker_cat_faces").fetchone())
        self.assertEqual(
            self.db.execute("""SELECT photo_id,name FROM regions
            LEFT JOIN labels ON region_id=id WHERE kind='person' ORDER BY 1""").fetchall(),
            [("b", "Sam"), ("c", None)],
        )
        self.assertEqual(
            self.db.execute("""SELECT x,y,w,h,embedding,name,cat_head FROM regions
            JOIN labels ON region_id=id WHERE kind='cat' ORDER BY photo_id""").fetchall(),
            [
                (*body.box, self.vector.tobytes(), "Fern", head)
                for head in ("[0.5, 0.2, 0.2, 0.2]", None, None)
            ],
        )

    def test_cat_cleanup_keeps_identity_reviews_and_separations_between_people(self) -> None:
        worker_tables(self.db)
        with self.db:
            self.db.execute("DROP TABLE worker_cat_faces")
            self.db.execute("UPDATE photos SET model='ready'")
            self.db.execute(
                """INSERT INTO regions(id,photo_id,kind,x,y,w,h,model)
                SELECT 'worker:cat:'||id,id,'cat',0,0,1,1,? FROM photos""",
                (CAT_MODEL,),
            )
            self.db.executemany(
                """INSERT INTO regions(id,photo_id,kind,x,y,w,h,model)
                VALUES(?,'a','person',.4,.4,.2,.2,?)""",
                [(f"worker:{i}", FACE_ONLY_MODEL) for i in range(4)] + [("drawn", "manual")],
            )
            self.db.execute("INSERT INTO labels VALUES('worker:0','Sam')")
            self.db.execute("INSERT INTO rejections VALUES('worker:1','Sam')")
            self.db.execute("UPDATE regions SET cluster_id='manual:pin' WHERE id='worker:2'")
            self.db.execute("""INSERT INTO subject_separations VALUES
                ('worker:0','apart',0),('worker:1','apart',1),('worker:3','apart',1)""")
        worker_tables(self.db)
        analysis = Analyzer(Path("missing-models"))
        clear = (np.array([[0.5, 0.5, 0.9, 0.9]]), np.array([0.94]), np.array([0.1]))
        with (
            patch.object(analysis, "_object_scores", return_value=clear),
            patch.object(analysis, "cat_face_context", return_value=([], None)),
            patch("worker.inference.CatHeadFinder.detect", return_value=(0.4, 0.4, 0.2, 0.2)),
        ):
            extend_regions(self.db, analysis)
            # Even clear evidence at a single resolution can't retire a separated face.
            self.assertEqual(self.db.execute("SELECT count(*) FROM regions").fetchone(), (8,))
            Image.new("RGB", (2400, 2000)).save(self.data / "a.jpg")
            with self.db:
                self.db.execute("INSERT INTO worker_cat_faces VALUES('a')")
            extend_regions(self.db, analysis)
        self.assertEqual(
            self.db.execute("SELECT id FROM regions WHERE kind='person' ORDER BY id").fetchall(),
            [("drawn",), ("worker:0",), ("worker:1",), ("worker:2",)],
        )
        self.assertEqual(
            self.db.execute("SELECT * FROM subject_separations ORDER BY region_id").fetchall(),
            [("worker:0", "apart", 0), ("worker:1", "apart", 1)],
        )

    def test_pending_rescan_does_not_restore_a_cat_face_or_hide_a_body(self) -> None:
        worker_tables(self.db)
        old = Region("person", (0.25, 0.3, 0.15, 0.2), FACE_ONLY_MODEL)
        new = Region("person", (0.62, 0.3, 0.15, 0.2), FACE_ONLY_MODEL)
        cat = Region("cat", (0.1, 0.1, 0.8, 0.7), CAT_MODEL)
        body = (0.1, 0.1, 0.35, 0.8)
        with self.db:
            self.db.execute("DROP TABLE worker_cat_faces")
            self.db.execute("UPDATE photos SET model='ready' WHERE id='a'")
            self.db.execute("INSERT INTO worker_face_rescan VALUES('a')")
            replace_regions(self.db, "a", [old, cat])
        worker_tables(self.db)
        analysis = Analyzer(Path("missing-models"))
        with (
            patch.object(analysis, "retry_faces", return_value=[new]) as rescan,
            patch.object(analysis, "_cat_face", return_value=True),
            patch.object(analysis, "_bodies", return_value=[body]),
        ):
            extend_regions(self.db, analysis)
        self.assertEqual(rescan.call_args.args[1], [])
        self.assertCountEqual(
            self.db.execute("SELECT model,x,y,w,h,cat_head FROM regions").fetchall(),
            [(CAT_MODEL, *cat.box, None), (BODY_MODEL, *body, None)],
        )

    def test_cat_face_is_filtered_before_a_refresh_can_hide_a_reviewed_neighbor(self) -> None:
        tiny = Region("person", (0.1, 0.1, 0.04, 0.04), FACE_ONLY_MODEL)
        cat_face = Region("person", (0.6, 0.4, 0.2, 0.2), FACE_ONLY_MODEL)
        with self.db:
            self.db.execute("UPDATE photos SET model='ready' WHERE id='a'")
            replace_regions(self.db, "a", [tiny, Region("cat", (0.3, 0.1, 0.6, 0.8), CAT_MODEL)])
            self.db.execute("INSERT INTO labels SELECT id,'Sam' FROM regions WHERE kind='person'")
        worker_tables(self.db)
        self.analysis.people.return_value = [cat_face, tiny]
        self.analysis.cat_faces.return_value = {0: cat_face.box}
        self.analysis.cat_face_context.return_value = ([], None)
        extend_regions(self.db, self.analysis)
        self.assertEqual(
            self.db.execute("""SELECT x,y,w,h,name FROM regions
            LEFT JOIN labels ON region_id=id WHERE kind='person'""").fetchall(),
            [(*tiny.box, "Sam")],
        )

    def test_cat_head_upgrade_resumes_per_photo_and_keeps_good_hints(self) -> None:
        with self.db:
            self.db.execute("CREATE TABLE worker_cat_thumbnail_retry(photo_id TEXT PRIMARY KEY)")
            self.db.execute("INSERT INTO worker_cat_thumbnail_retry VALUES('b')")
            self.db.execute("CREATE TABLE worker_cat_tilt_retry(photo_id TEXT PRIMARY KEY)")
            self.db.execute("INSERT INTO worker_cat_tilt_retry VALUES('a')")
            self.db.execute("UPDATE photos SET excluded=id='b'")
            self.db.execute(
                """INSERT INTO regions(id,photo_id,kind,x,y,w,h,model,cat_head) VALUES
                    ('worker:a:left','a','cat',.05,.1,.25,.7,?1,'null'),
                    ('worker:a:middle','a','cat',.35,.1,.25,.7,?1,'[0.45,0.3,0.03,0.06]'),
                    ('worker:a:right','a','cat',.7,.1,.25,.7,?1,'[0.73,0.2,0.18,0.3]'),
                    ('worker:b','b','cat',.1,.1,.8,.7,?1,'[0.5,0.3]'),
                    ('worker:c','c','cat',.1,.1,.8,.7,?1,NULL),
                    ('drawn','a','cat',.1,.85,.25,.1,'manual',NULL),
                    ('other','a','cat',.6,.85,.25,.1,?1,'null')""",
                (CAT_MODEL,),
            )
        worker_tables(self.db)
        self.assertIsNone(
            self.db.execute("""SELECT 1 FROM sqlite_schema WHERE name IN (
                'worker_cat_thumbnail_retry','worker_cat_tilt_retry')""").fetchone()
        )
        queue = "SELECT photo_id FROM worker_cat_head_retry ORDER BY 1"
        self.assertEqual(self.db.execute(queue).fetchall(), [("a",), ("b",)])
        middle = (0.4, 0.2, 0.16, 0.3)
        head = (0.4, 0.2, 0.3, 0.6)
        with patch(
            "worker.index.CatHeadFinder.locate",
            side_effect=[None, InterruptedError, None, middle, head, head],
        ) as scan:
            with self.assertRaises(InterruptedError):
                find_cat_heads(self.db, self.analysis)
            self.assertEqual(self.db.execute(queue).fetchall(), [("a",), ("b",)])
            worker_tables(self.db)
            find_cat_heads(self.db, self.analysis)
            self.assertEqual(scan.call_count, 5)
            self.assertEqual(scan.call_args_list[3].kwargs["previous"], (0.45, 0.3, 0.03, 0.06))
            self.assertEqual(self.db.execute(queue).fetchall(), [("b",)])
            with self.writer:
                self.writer.execute("UPDATE photos SET excluded=0 WHERE id='b'")
            find_cat_heads(self.db, self.analysis)
            worker_tables(self.db)
            find_cat_heads(self.db, self.analysis)
        self.assertEqual(scan.call_count, 6)
        self.assertEqual(self.db.execute(queue).fetchall(), [])
        self.assertEqual(
            self.db.execute("SELECT id,cat_head FROM regions ORDER BY id").fetchall(),
            [
                ("drawn", None),
                ("other", "null"),
                ("worker:a:left", "null"),
                ("worker:a:middle", "[0.4, 0.2, 0.16, 0.3]"),
                ("worker:a:right", "[0.73,0.2,0.18,0.3]"),
                ("worker:b", "[0.4, 0.2, 0.3, 0.6]"),
                ("worker:c", "[0.4, 0.2, 0.3, 0.6]"),
            ],
        )

    def test_new_cat_with_a_muzzle_hint_still_gets_one_thumbnail_retry(self) -> None:
        worker_tables(self.db)
        muzzle: Box = (0.5, 0.4, 0.1, 0.2)
        cat = Region("cat", (0.1, 0.1, 0.8, 0.7), CAT_MODEL, cat_head=muzzle)
        thumb = self.data / "thumb.jpg"
        with self.db:
            self.db.execute("UPDATE photos SET thumb=? WHERE id='a'", (str(thumb),))
            replace_regions(self.db, "a", [cat])
        with patch("worker.index.CatHeadFinder.locate", return_value=muzzle) as scan:
            find_cat_heads(self.db, self.analysis)
            worker_tables(self.db)
            find_cat_heads(self.db, self.analysis)
        scan.assert_called_once()
        self.assertEqual(scan.call_args.kwargs["thumbnail"], thumb)
        self.assertEqual(scan.call_args.kwargs["previous"], muzzle)

    def test_cat_heads_leave_neighbors_intact_and_reject_rival_geometry(self) -> None:
        worker_tables(self.db)
        with self.db:
            self.db.execute(
                """INSERT INTO regions(id,photo_id,kind,x,y,w,h,model)
                   SELECT 'worker:'||id,id,'cat',.1,.1,.8,.7,? FROM photos""",
                (CAT_MODEL,),
            )
            self.db.execute(
                """INSERT INTO regions(id,photo_id,kind,x,y,w,h,model,cat_head) VALUES
                    ('person','a','person',.05,.05,.9,.9,?,NULL),
                    ('drawn','b','cat',.4,.2,.26,.3,'manual',NULL),
                    ('worker:neighbor','c','cat',.55,.1,.4,.7,?,'[0.45,0.2,0.27,0.3]')""",
                (BODY_MODEL, CAT_MODEL),
            )
        self.analysis.confirms_cat_head.return_value = True
        head: Box = (0.4, 0.2, 0.26, 0.3)  # Its center is outside the neighboring cat's body.

        def locate(*_args: object, verify: VerifyHead, **_options: object) -> Box | None:
            return head if verify(head, False) else None

        with patch("worker.index.CatHeadFinder.locate", side_effect=locate):
            find_cat_heads(self.db, self.analysis)
        self.analysis.confirms_cat_head.assert_called_once()  # An enclosing person body is fine.
        self.assertEqual(
            self.db.execute("SELECT id,cat_head FROM regions ORDER BY id").fetchall(),
            [
                ("drawn", None),
                ("person", None),
                ("worker:a", "[0.4, 0.2, 0.26, 0.3]"),
                ("worker:b", "null"),
                ("worker:c", "null"),
                ("worker:neighbor", "[0.45,0.2,0.27,0.3]"),
            ],
        )

    def test_two_cats_claiming_the_same_head_both_keep_their_body_boxes(self) -> None:
        worker_tables(self.db)
        with self.db:
            self.db.execute(
                """INSERT INTO regions(id,photo_id,kind,x,y,w,h,model) VALUES
                    ('worker:left','a','cat',.1,.1,.4,.7,?1),
                    ('worker:right','a','cat',.5,.1,.4,.7,?1)""",
                (CAT_MODEL,),
            )
        # Each center belongs to one body, but the windows describe the same face.
        with patch(
            "worker.index.CatHeadFinder.locate",
            side_effect=[(0.38, 0.2, 0.2, 0.2), (0.42, 0.2, 0.2, 0.2)],
        ):
            find_cat_heads(self.db, self.analysis)
        self.assertEqual(
            self.db.execute("SELECT cat_head FROM regions").fetchall(), [("null",)] * 2
        )

    def test_group_retries_when_only_the_contrast_window_is_a_cat(self) -> None:
        worker_tables(self.db)
        cat = Region("cat", (0.1, 0.1, 0.35, 0.7), CAT_MODEL)
        neighbor = Region("cat", (0.55, 0.1, 0.35, 0.7), "manual")
        with self.db:
            replace_regions(self.db, "a", [cat, neighbor])
        self.analysis.confirms_cat_head.side_effect = [False, True]

        def windows(_gray: object, _side: int, angles: Iterable[int]) -> Iterator[_Hit]:
            # At the two different image scales these hits describe different faces.
            for angle in angles:
                for extended in (False, True):
                    yield _Hit(80, 120, 64, angle, extended)

        with patch("worker.index.CatHeadFinder._windows", side_effect=windows):
            find_cat_heads(self.db, self.analysis)
        self.assertEqual(self.analysis.confirms_cat_head.call_count, 2)
        y = self.db.execute(
            "SELECT json_extract(cat_head,'$[1]') FROM regions WHERE model=?", (CAT_MODEL,)
        ).fetchone()[0]
        self.assertGreater(y, 0.35)  # Only the second window is this far down.

    def test_cat_head_retry_keeps_reviews_and_yields_if_a_human_face_moves(self) -> None:
        blob = self.vector.tobytes()
        with self.db:
            self.db.execute(
                """INSERT INTO regions(id,photo_id,kind,x,y,w,h,model,embedding,cat_head)
                   SELECT 'worker:'||id,id,'cat',.1,.1,.8,.7,?,?,
                          CASE WHEN id='c' THEN 'null' END FROM photos""",
                (CAT_MODEL, blob),
            )
            self.db.execute("INSERT INTO labels VALUES('worker:a','Fern')")
            self.db.execute(
                """INSERT INTO regions(id,photo_id,kind,x,y,w,h,model)
                   VALUES('person','c','person',.1,.2,.2,.2,?)""",
                (FACE_ONLY_MODEL,),
            )
        worker_tables(self.db)
        self.analysis.confirms_cat_head.return_value = True
        head: Box = (0.6, 0.2, 0.2, 0.2)

        def locate(*_args: object, verify: VerifyHead, **_options: object) -> Box | None:
            if scan.call_count == 2:
                return None
            if scan.call_count == 3:
                with self.writer:
                    self.writer.execute("UPDATE regions SET x=.6 WHERE id='person'")
            return head if verify(head, False) else None

        with patch("worker.index.CatHeadFinder.locate", side_effect=locate) as scan:
            find_cat_heads(self.db, self.analysis)
            self.assertEqual(
                self.db.execute("SELECT photo_id FROM worker_cat_head_retry").fetchall(),
                [("c",)],
            )
            find_cat_heads(self.db, self.analysis)
            find_cat_heads(self.db, self.analysis)
        self.assertEqual(scan.call_count, 4)
        self.analysis.confirms_cat_head.assert_called_once()  # The moved face vetoes the retry.
        self.assertEqual(
            self.db.execute("SELECT id,cat_head FROM regions ORDER BY id").fetchall(),
            [
                ("person", None),
                ("worker:a", "[0.6, 0.2, 0.2, 0.2]"),
                ("worker:b", "null"),
                ("worker:c", "null"),
            ],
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

    def test_people_refresh_runs_once_for_existing_photos_and_defers_exclusions(self) -> None:
        # A is small and had no people; B is excluded; C is a new upload.
        with self.db:
            self.db.execute(
                "UPDATE photos SET model=?,embedding=?,excluded=id='b' WHERE id!='c'",
                (self.analysis.version, self.vector.tobytes()),
            )
        worker_tables(self.db)
        self.analysis.image_vector.return_value = self.vector
        upload = Region("person", (0.3, 0.1, 0.2, 0.25), PERSON_MODEL, self.vector)
        refreshed = Region("person", (0.1, 0.2, 0.2, 0.25), FACE_ONLY_MODEL)
        self.analysis.regions.return_value = [upload]
        self.analysis.people.return_value = [refreshed]

        self.assertEqual(analyze_photos(self.db, self.analysis), 1)
        extend_regions(self.db, self.analysis)
        self.analysis.people.assert_called_once()
        query = "SELECT photo_id,x,y,w,h,model FROM regions ORDER BY photo_id"
        self.assertEqual(
            self.db.execute(query).fetchall(),
            [("a", *refreshed.box, refreshed.model), ("c", *upload.box, upload.model)],
        )

        with self.writer:
            self.writer.execute("UPDATE photos SET excluded=0 WHERE id='b'")
        worker_tables(self.db)
        extend_regions(self.db, self.analysis)
        extend_regions(self.db, self.analysis)
        self.assertEqual(self.analysis.people.call_count, 2)
        self.analysis.regions.assert_called_once()
        self.assertEqual(
            self.db.execute(query).fetchall(),
            [
                ("a", *refreshed.box, refreshed.model),
                ("b", *refreshed.box, refreshed.model),
                ("c", *upload.box, upload.model),
            ],
        )

    def test_upgrade_rescans_faces_once_without_replacing_reviews(self) -> None:
        worker_tables(self.db)
        with self.db:
            # A finished the old tilt pass; B is still queued and has no regions.
            self.db.execute("DROP TABLE worker_face_rescan")
            self.db.execute("""CREATE TABLE worker_face_tilts(
                photo_id TEXT PRIMARY KEY REFERENCES photos(id) ON DELETE CASCADE)""")
            self.db.execute("INSERT INTO worker_face_tilts VALUES('b')")
            self.db.execute("UPDATE photos SET model='ready',excluded=id='c'")
            self.db.execute("""INSERT INTO photos(id,width,height,source,thumb,model)
                SELECT 'd',width,height,source,thumb,model FROM photos WHERE id='a'""")
            self.db.execute("INSERT INTO worker_people_refresh VALUES('d','[]')")
            self.db.execute(
                """INSERT INTO regions(id,photo_id,kind,x,y,w,h,model,manual_model) VALUES
                   ('face','a','person',.1,.2,.04,.04,?,NULL),
                   ('drawn','a','person',.5,.1,.4,.4,'manual',?),
                   ('worker:body','a','person',.2,.05,.2,.6,?,NULL)""",
                (FACE_ONLY_MODEL, PERSON_MODEL, BODY_MODEL),
            )
            self.db.execute("INSERT INTO labels VALUES('face','Rose'),('drawn','Fern')")
            self.db.execute("INSERT INTO rejections VALUES('face','Sam')")
            self.db.execute("INSERT INTO subject_separations VALUES('face','apart',1)")
        vector = np.eye(1, 128, dtype=VECTOR_DTYPE)[0]
        found = Region("person", (0.101, 0.201, 0.04, 0.04), PERSON_MODEL, vector)
        large = Region("person", (0.3, 0.55, 0.2, 0.2), FACE_ONLY_MODEL)
        added = Region("person", (0.25, 0.1, 0.06, 0.06), FACE_ONLY_MODEL)

        def retry(_image: Image.Image, known: list[Region]) -> list[Region]:
            if known:
                # Reject the large addition: it would make Rose background.
                return [found if r.model == FACE_ONLY_MODEL else r for r in known] + [large, added]
            with self.writer:
                self.writer.execute(
                    "UPDATE photos SET source=? WHERE id='b'", (str(self.data / "c.jpg"),)
                )
            return [large]

        self.analysis.retry_faces.side_effect = retry
        self.analysis.recognize_drawing.return_value = (vector, False)
        worker_tables(self.db)
        self.assertEqual(
            self.db.execute("SELECT photo_id FROM worker_face_rescan ORDER BY photo_id").fetchall(),
            [("a",), ("b",), ("c",)],
        )
        extend_regions(self.db, self.analysis)
        self.assertEqual(self.analysis.retry_faces.call_count, 2)
        # Only the new face remains, not the body fallback from before the rescan.
        automatic = """SELECT photo_id,x,y,w,h FROM regions
                       WHERE id GLOB 'worker:*' ORDER BY photo_id"""
        self.assertEqual(self.db.execute(automatic).fetchall(), [("a", *added.box)])
        self.assertEqual(
            self.db.execute("""SELECT id,model,x,y,w,h,embedding,background
                FROM classified_regions WHERE id IN ('drawn','face') ORDER BY id""").fetchall(),
            [
                ("drawn", "manual", 0.5, 0.1, 0.4, 0.4, vector.tobytes(), 0),
                ("face", PERSON_MODEL, 0.1, 0.2, 0.04, 0.04, vector.tobytes(), 0),
            ],
        )
        self.assertEqual(
            dict(self.db.execute("SELECT * FROM labels")), {"face": "Rose", "drawn": "Fern"}
        )
        self.assertEqual(self.db.execute("SELECT * FROM rejections").fetchall(), [("face", "Sam")])
        self.assertEqual(
            self.db.execute("SELECT * FROM subject_separations").fetchall(), [("face", "apart", 1)]
        )
        with self.writer:
            self.writer.execute("UPDATE photos SET excluded=0 WHERE id='c'")
        self.analysis.retry_faces.side_effect = [[large], []]  # B retries; C misses.
        for _ in range(2):
            worker_tables(self.db)
            extend_regions(self.db, self.analysis)
        self.analysis.people.assert_called_once()
        self.analysis.recognize_drawing.assert_called_once()
        self.assertEqual(self.analysis.retry_faces.call_count, 4)
        self.assertEqual(
            self.db.execute(automatic).fetchall(), [("a", *added.box), ("b", *large.box)]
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
        self.analysis.people.assert_not_called()
        self.assertEqual(self.analysis.recognize_drawing.call_count, 2)
        suggestions(self.db)
        self.assertEqual(self.db.execute(query).fetchone(), ("Rose",))
        with self.db:
            self.db.execute("UPDATE photos SET excluded=1 WHERE id='b'")
        suggestions(self.db)
        self.assertEqual(self.db.execute(query).fetchone(), (None,))

    def test_people_refresh_replaces_boxes_and_keeps_only_matching_face_reviews(self) -> None:
        blob = self.vector.tobytes()
        face = Region("person", (0.12, 0.15, 0.18, 0.2), PERSON_MODEL, self.vector)
        drawn = Region("person", (0.33, 0.12, 0.2, 0.21), PERSON_MODEL, self.vector)
        tiny = Region("person", (0.91, 0.55, 0.06, 0.07), FACE_ONLY_MODEL)
        ambiguous = Region("person", (0.16, 0.56, 0.14, 0.18), FACE_ONLY_MODEL)
        narrow = Region("person", (0.55, 0.2, 0.2, 0.2), FACE_ONLY_MODEL)
        body = Region("person", (0.4, 0.1, 0.2, 0.7), BODY_MODEL)
        faces = [face, drawn, tiny, ambiguous, narrow]
        with self.db:
            self.db.execute("UPDATE photos SET model='ready',embedding=? WHERE id!='c'", (blob,))
            self.db.execute(
                "UPDATE photos SET captured_at='2015-01-02',date_override='2015-01-03' WHERE id='a'"
            )
            self.db.executemany(
                """INSERT INTO regions(id,photo_id,kind,x,y,w,h,model)
                   VALUES(?,?,'person',?,?,?,?,?)""",
                [
                    ("face", "a", 0.1, 0.15, 0.18, 0.2, FACE_ONLY_MODEL),
                    ("drawn", "a", 0.32, 0.1, 0.23, 0.25, "manual"),
                    ("tiny", "a", 0.9, 0.55, 0.08, 0.08, FACE_ONLY_MODEL),
                    ("claim1", "a", 0.15, 0.55, 0.17, 0.2, "manual"),
                    ("claim2", "a", 0.14, 0.54, 0.19, 0.22, "manual"),
                    # IoU .70, but the drawing covers less than 75% of the face.
                    ("narrow", "a", 0.58, 0.2, 0.14, 0.2, "manual"),
                    ("missed", "a", 0.8, 0.2, 0.12, 0.14, FACE_ONLY_MODEL),
                    ("unnamed-body", "a", 0.7, 0.5, 0.2, 0.4, BODY_MODEL),
                    ("named-body", "b", *body.box, "yolox22-person:v2"),
                ],
            )
            self.db.execute(
                """INSERT INTO regions(id,photo_id,kind,x,y,w,h,model,cat_head)
                   VALUES('cat','a','cat',.1,.3,.4,.5,?,'[0.1,0.3,0.2,0.2]')""",
                (CAT_MODEL,),
            )
            self.db.execute("UPDATE regions SET cluster_id='manual:split' WHERE id='drawn'")
            self.db.execute("""INSERT INTO labels VALUES
                ('face','Rose'),('drawn','Fern'),('tiny','Ava'),('named-body','Ivy'),
                ('claim1','Sam'),('claim2','Alex'),('narrow','Kim'),('missed','Pat'),
                ('cat','Ash')""")
            self.db.execute(
                "INSERT INTO rejections SELECT id,'Jamie' FROM regions WHERE kind='person'"
            )
            self.db.execute(
                "INSERT INTO subject_separations SELECT region_id,'apart',1 FROM rejections"
            )
            self.db.execute("INSERT INTO photo_themes VALUES('a','Easter',0)")
            self.db.execute(
                "INSERT INTO theme_scores SELECT 'a',id,.91 FROM themes WHERE name='Christmas'"
            )
        queries = [
            "SELECT * FROM photos ORDER BY id",
            "SELECT * FROM regions WHERE kind='cat'",
            "SELECT * FROM photo_themes",
            "SELECT * FROM theme_scores",
        ]
        before = [self.db.execute(sql).fetchall() for sql in queries]
        self.analysis.people.side_effect = [faces, [body]]
        worker_tables(self.db)
        extend_regions(self.db, self.analysis)

        self.assertEqual([self.db.execute(sql).fetchall() for sql in queries], before)
        self.assertCountEqual(
            self.db.execute("SELECT photo_id,x,y,w,h,model FROM regions WHERE kind='person'"),
            [("a", *r.box, r.model) for r in faces] + [("b", *body.box, body.model)],
        )
        self.assertEqual(
            self.db.execute("""SELECT id,x,embedding,cluster_id FROM regions
                WHERE id IN ('drawn','face','tiny') ORDER BY id""").fetchall(),
            [
                ("drawn", drawn.box[0], blob, "manual:split"),
                ("face", face.box[0], blob, None),
                ("tiny", tiny.box[0], None, None),
            ],
        )
        self.assertEqual(
            dict(self.db.execute("SELECT * FROM labels")),
            {"cat": "Ash", "drawn": "Fern", "face": "Rose"},
        )
        # The small face is now background: its name goes, but its other reviews remain.
        kept = ["drawn", "face", "tiny"]
        self.assertCountEqual(
            self.db.execute("SELECT * FROM rejections"), [(r, "Jamie") for r in kept]
        )
        self.assertCountEqual(
            self.db.execute("SELECT * FROM subject_separations"), [(r, "apart", 1) for r in kept]
        )

    def test_interrupted_refresh_drops_disputed_name_and_withdraws_stale_guesses(self) -> None:
        with self.db:
            self.db.execute("UPDATE photos SET model='ready' WHERE id!='c'")
            self.db.execute("""INSERT INTO regions(
                id,photo_id,kind,x,y,w,h,model,manual_conflict,suggested_name) VALUES
                ('disputed','a','person',.1,.1,.3,.4,'manual',1,NULL),
                ('guess','b','person',.1,.1,.3,.4,'yunet23-sface21:v1',0,'Rose')""")
            self.db.execute("INSERT INTO labels VALUES('disputed','Rose')")
        face = Region("person", (0.1, 0.1, 0.3, 0.4), PERSON_MODEL, self.vector)
        self.analysis.people.side_effect = [[face], InterruptedError, [face]]
        self.analysis.confirms_drawing.return_value = False
        worker_tables(self.db)
        with self.assertRaises(InterruptedError):
            extend_regions(self.db, self.analysis)
        self.assertIsNone(self.db.execute("SELECT 1 FROM labels").fetchone())
        self.assertEqual(
            self.db.execute("SELECT suggested_name FROM regions WHERE id='guess'").fetchone(),
            (None,),
        )
        worker_tables(self.db)
        extend_regions(self.db, self.analysis)
        self.assertEqual(self.analysis.people.call_count, 3)
        self.assertEqual(
            self.db.execute("SELECT photo_id,model FROM regions ORDER BY photo_id").fetchall(),
            [("a", PERSON_MODEL), ("b", PERSON_MODEL)],
        )

    def test_people_refresh_retries_stale_inference_without_discarding_a_new_drawing(self) -> None:
        with self.db:
            self.db.execute("UPDATE photos SET model='ready' WHERE id='a'")
            self.db.execute(
                """INSERT INTO regions(id,photo_id,kind,x,y,w,h,model)
                   VALUES('old','a','person',.1,.1,.2,.2,?)""",
                (FACE_ONLY_MODEL,),
            )
            self.db.execute("INSERT INTO subject_separations VALUES('old','apart',0)")
        worker_tables(self.db)
        face = Region("person", (0.12, 0.1, 0.2, 0.2), FACE_ONLY_MODEL)
        edits = iter(
            [
                ("UPDATE photos SET source=? WHERE id='a'", (str(self.data / "b.jpg"),)),
                ("UPDATE subject_separations SET side=1 WHERE region_id='old'", ()),
                ("UPDATE regions SET x=.11 WHERE id='old'", ()),
                (
                    """INSERT INTO regions(id,photo_id,kind,x,y,w,h,model)
                       VALUES('new','a','person',.6,.2,.04,.04,'manual')""",
                    (),
                ),
            ]
        )

        def detect(_image: Image.Image) -> list[Region]:
            sql, params = next(edits)
            with self.writer:
                self.writer.execute(sql, params)
            return [face]

        query = "SELECT id,x FROM regions WHERE model!='manual'"
        self.analysis.people.side_effect = detect
        for edit, x in [("source", 0.1), ("decision", 0.1), ("geometry", 0.11), ("drawing", 0.11)]:
            with self.subTest(edit=edit):
                extend_regions(self.db, self.analysis)
                self.assertEqual(self.db.execute(query).fetchall(), [("old", x)])

        # The new drawing would become background and lose its name if promoted.
        with self.writer:
            self.writer.execute("INSERT INTO labels VALUES('new','Rose')")
        self.analysis.people.side_effect = None
        self.analysis.people.return_value = [
            face,
            Region("person", (0.6, 0.2, 0.04, 0.04), FACE_ONLY_MODEL),
        ]
        extend_regions(self.db, self.analysis)
        extend_regions(self.db, self.analysis)
        self.assertEqual(self.analysis.people.call_count, 5)
        self.assertIn(("old", face.box[0]), self.db.execute(query).fetchall())
        self.assertEqual(
            self.db.execute("""SELECT model,x,name FROM regions JOIN labels ON id=region_id
                               WHERE id='new'""").fetchone(),
            ("manual", 0.6, "Rose"),
        )
        self.assertEqual(
            self.db.execute("SELECT * FROM subject_separations").fetchall(), [("old", "apart", 1)]
        )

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
                    self.assertIn(str(Path(tmp) / filename), str(raised.exception))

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
                self.assertRaises(ValueError),
            ):
                analysis.regions(image, cats_only=True)


@unittest.skipUnless(os.environ.get("STILLROOM_MODEL_SMOKE") == "1", "requires the pinned models")
class RealInferenceTest(unittest.TestCase):
    model_dir = Path(os.environ.get("STILLROOM_TEST_MODEL_DIR", str(models.MODEL_DIR)))

    def test_cat_face_check_keeps_a_real_face_inside_an_oversized_cat(self) -> None:
        analysis = Analyzer(self.model_dir)
        with Image.open(FIXTURES / "astronaut.jpg") as image:
            (face,) = analysis.people(image)
            cat = Region("cat", (0.05, 0.01, 0.9, 0.8), CAT_MODEL)
            self.assertFalse(analysis.cat_faces(image, [face], [cat]))
        with Image.open(FIXTURES / "cat.jpg") as image:
            face = Region("person", (0.16, 0.19, 0.22, 0.28), FACE_ONLY_MODEL)
            with patch.object(analysis, "people", return_value=[face]):
                (cat,) = analysis.regions(image)
            self.assertEqual(cat.kind, "cat")
            self.assertEqual(cat.cat_head, face.box)
            self.assertNotEqual(cat.box, face.box)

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
