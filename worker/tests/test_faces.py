import os
import unittest
from dataclasses import replace
from pathlib import Path

import numpy as np
from PIL import Image, ImageEnhance

from worker import models
from worker.inference import BODY_MODEL, FACE_ONLY_MODEL, PERSON_MODEL, Analyzer, Region
from worker.tests.support import FIXTURES


class FaceRecoveryTest(unittest.TestCase):
    def test_tiny_miss_keeps_its_box_and_gets_the_face_only_tag(self) -> None:
        analysis = Analyzer(Path("missing-models"))
        box = (0.25, 0.25, 0.02, 0.02)
        weak = Region("person", box, PERSON_MODEL)
        body = Region("person", box, BODY_MODEL)
        photo = Image.new("RGB", (128, 128))
        self.assertEqual(
            analysis.recover_faces(photo, [weak, body]),
            [Region("person", box, FACE_ONLY_MODEL), body],
        )


@unittest.skipUnless(os.environ.get("STILLROOM_MODEL_SMOKE") == "1", "requires the pinned models")
class RealFaceRecoveryTest(unittest.TestCase):
    def setUp(self) -> None:
        self.analysis = Analyzer(
            Path(os.environ.get("STILLROOM_TEST_MODEL_DIR", str(models.MODEL_DIR)))
        )
        with Image.open(FIXTURES / "astronaut.jpg") as image:
            self.portrait = image.copy()
        (self.reference,) = self.analysis._faces(np.asarray(self.portrait))

    def test_retries_small_and_low_confidence_faces(self) -> None:
        small = Image.new("RGB", (640, 480), "#303030")
        small.paste(self.portrait.resize((144, 144)), (15, 100))
        dark = ImageEnhance.Brightness(self.portrait).enhance(0.07)
        for photo in (small, dark):
            with self.subTest(size=photo.size):
                (weak,) = self.analysis._faces(np.asarray(photo))
                self.assertIsNone(weak.embedding)
                (face,) = self.analysis.recover_faces(photo, [replace(weak, model=PERSON_MODEL)])
                self.assert_matches_reference(face)
        (unchanged,) = self.analysis.recover_faces(self.portrait, [self.reference])
        self.assertIs(unchanged, self.reference)

    def test_body_only_yolox_detection_recovers_a_face_on_upload(self) -> None:
        photo = Image.new("RGB", (640, 480), "#303030")
        dim = ImageEnhance.Brightness(self.portrait.resize((128, 128))).enhance(0.12)
        photo.paste(dim, (1, 3))
        self.assertEqual(self.analysis._faces(np.asarray(photo)), [])
        (face,) = self.analysis.regions(photo)
        self.assert_matches_reference(face)
        self.assertLess(face.box[2] * photo.width, 30)  # Return the face, not the body box.

    def test_ambiguous_body_or_already_claimed_face_is_not_recovered(self) -> None:
        group = Image.new("RGB", (1024, 512))
        group.paste(self.portrait, (0, 0))
        group.paste(self.portrait.transpose(Image.Transpose.FLIP_LEFT_RIGHT), (512, 0))
        ambiguous = Region("person", (0.02, 0.02, 0.94, 0.96), BODY_MODEL)
        self.assertEqual(self.analysis.recover_faces(group, [ambiguous]), [ambiguous])

        body = Region("person", (0.02, 0.02, 0.9, 0.96), BODY_MODEL)
        manual = Region("person", self.reference.box, "manual")
        for claimed in (manual, self.reference):
            unchanged, missed = self.analysis.recover_faces(self.portrait, [claimed, body])
            self.assertIs(unchanged, claimed)
            self.assertIs(missed, body)

    def assert_matches_reference(self, face: Region) -> None:
        self.assertEqual(face.model, PERSON_MODEL)
        assert face.embedding is not None and self.reference.embedding is not None
        self.assertEqual(face.embedding.shape, (128,))
        self.assertAlmostEqual(float(np.linalg.norm(face.embedding)), 1.0, delta=1e-4)
        self.assertGreater(float(face.embedding @ self.reference.embedding), 0.60)
