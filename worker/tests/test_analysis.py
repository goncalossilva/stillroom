import os
import shutil
import sqlite3
import tempfile
import unittest
from contextlib import closing
from pathlib import Path
from unittest.mock import Mock, patch

import numpy as np
from PIL import Image

from worker import models
from worker.index import analyze_photos, candidate, replace_regions, run, suggestions
from worker.inference import CAT_MODEL, PERSON_MODEL, Analyzer, Region, Vector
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

    def test_reanalysis_preserves_reviewed_regions_and_rejections(self) -> None:
        db = sqlite3.connect(":memory:")
        self.addCleanup(db.close)
        test_catalog(db)
        vector = np.array([1.0, 0.0], dtype="<f4")
        ids = []
        for pid in ("1", "2", "3"):
            db.execute(
                "INSERT INTO photos(id,width,height,source,thumb) VALUES(?,200,100,'','')", (pid,)
            )
            replace_regions(
                db, pid, [Region("person", (0.25, 0.25, 0.5, 0.5), PERSON_MODEL, vector)]
            )
            rid = db.execute("SELECT id FROM regions WHERE photo_id=?", (pid,)).fetchone()[0]
            ids.append(rid)
        db.executemany("INSERT INTO labels VALUES(?, ?)", [(ids[0], "Family"), (ids[1], "family")])
        suggestions(db)
        self.assertEqual(
            db.execute("SELECT suggested_name FROM regions WHERE id=?", (ids[2],)).fetchone(),
            ("Family",),
        )
        db.execute("INSERT INTO rejections VALUES(?, 'FAMILY')", (ids[2],))
        suggestions(db)
        self.assertEqual(
            db.execute("SELECT suggested_name FROM regions WHERE id=?", (ids[2],)).fetchone(),
            (None,),
        )
        for pid in ("1", "2", "3"):
            replace_regions(db, pid, [])
        self.assertEqual(db.execute("SELECT count(*) FROM regions").fetchone(), (3,))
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


class ModelLoadTest(unittest.TestCase):
    def test_missing_model_fails_only_on_use(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            analysis = Analyzer(Path(tmp))
            for name, filename in (
                ("encoder", "embeddinggemma.litertlm"),
                ("yolox", "yolox.onnx"),
                ("yunet", "yunet.onnx"),
                ("sface", "sface.onnx"),
                ("pet", "pet.onnx"),
            ):
                with self.subTest(model=filename):
                    with self.assertRaises(FileNotFoundError) as raised:
                        getattr(analysis, name)
                    self.assertEqual(str(raised.exception), f"missing model file: {tmp}/{filename}")


@unittest.skipUnless(os.environ.get("STILLROOM_MODEL_SMOKE") == "1", "requires the pinned models")
class RealInferenceTest(unittest.TestCase):
    model_dir = Path(os.environ.get("STILLROOM_TEST_MODEL_DIR", str(models.MODEL_DIR)))

    def test_face_only_cat_crop_does_not_enroll_an_identity(self) -> None:
        analysis = Analyzer(self.model_dir)
        with Image.open(FIXTURES / "cat.jpg") as image:
            regions = analysis.regions(image.crop((80, 67, 252, 238)))
        cats = [r for r in regions if r.kind == "cat"]
        self.assertTrue(cats, "the close-up must still be detected for manual review")
        for cat in cats:
            self.assertIsNone(cat.embedding)

    def test_offline_scan_scores_bilingual_themes_and_similar_scenes(self) -> None:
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
            root, data = Path(tmp) / "photos", Path(tmp) / "data"
            shutil.copytree(FIXTURES, root)
            with Image.open(root / "cat.jpg") as image:
                resized = image.resize((480, 360), Image.Resampling.LANCZOS)
                resized.save(root / duplicate, quality=75)
            data.mkdir()
            with closing(sqlite3.connect(data / "stillroom.sqlite3")) as db:
                test_catalog(db)
                db.execute("DELETE FROM themes")
                db.executemany(
                    "INSERT INTO themes(name,description) VALUES(?,?)",
                    [(name, prompt) for name, prompt, _ in themes],
                )
                db.commit()
                with (
                    patch.dict(os.environ, {"LIBRARY_MARKER": ""}),
                    patch("urllib.request.urlopen", side_effect=AssertionError("offline")),
                ):
                    run(root, data, model_dir=self.model_dir, settle=0)
                    images = {
                        path: self.unit_vector(blob)
                        for path, blob in db.execute(
                            "SELECT path,embedding FROM photos p JOIN paths t ON p.id=t.photo_id"
                        )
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
                               JOIN paths p ON p.photo_id=r.photo_id WHERE p.path!=?""",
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
                        run(root, data, model_dir=self.model_dir, settle=0)
                    updated = self.theme_scores(db)
                    self.assertEqual(updated.keys(), scores.keys())
                    for path, theme in scores:
                        original_theme = "Cat (Portuguese)" if theme == "Passagem de Ano" else theme
                        expected = scores[path, original_theme]
                        with self.subTest(edited=True, theme=theme, path=path):
                            self.assertAlmostEqual(updated[path, theme], expected, delta=1e-5)

                    # Once all images and prompts are cached, a scan need not open any weights.
                    run(root, data, model_dir=Path(tmp) / "no-models", settle=0)
                    self.assertEqual(self.theme_scores(db), updated)

    def unit_vector(self, blob: bytes) -> Vector:
        vector = np.frombuffer(blob, "<f4")
        self.assertEqual(vector.shape, (768,))
        self.assertAlmostEqual(float(np.linalg.norm(vector)), 1.0, delta=1e-4)
        return vector

    def theme_scores(self, db: sqlite3.Connection) -> dict[tuple[str, str], float]:
        return {
            (path, theme): score
            for path, theme, score in db.execute(
                """SELECT p.path,t.name,s.score FROM theme_scores s
                   JOIN paths p ON p.photo_id=s.photo_id JOIN themes t ON t.id=s.theme_id"""
            )
        }
