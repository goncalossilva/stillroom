import os
import unittest
from dataclasses import replace
from itertools import cycle
from pathlib import Path
from unittest.mock import patch

import numpy as np
from PIL import Image, ImageEnhance

from worker import models
from worker.inference import (
    BODY_MODEL,
    CAT_MODEL,
    FACE_ONLY_MODEL,
    PERSON_MODEL,
    Analyzer,
    Region,
    match_faces,
)
from worker.tests.support import FIXTURES


class FaceRecoveryTest(unittest.TestCase):
    def test_cat_faces_need_local_agreement_and_no_human_in_either_view(self) -> None:
        analysis = Analyzer(Path("missing-models"))
        image = Image.new("RGB", (320, 200))
        cat = Region("cat", (0.1, 0.1, 0.85, 0.8), CAT_MODEL)
        face = Region("person", (0.5, 0.3, 0.2, 0.4), FACE_ONLY_MODEL)
        # A rival query can find a real person in the same part of the crop.
        center = np.array([[0.5, 0.5, 0.9, 0.9], [0.5, 0.5, 0.6, 0.7]])
        corner = np.array([[0.1, 0.1, 0.2, 0.2], [0.5, 0.5, 0.6, 0.7]])
        clear = (center, np.array([0.94, 0.02]), np.array([0.1, 0.1]))
        for disputed in (
            (center, np.array([0.94, 0.02]), np.array([0.1, 0.55])),
            (center, np.array([0.6, 0.02]), np.array([0.1, 0.1])),
            (corner, np.array([0.94, 0.02]), np.array([0.1, 0.1])),
        ):
            for views in ([clear, disputed], [disputed, clear]):
                with patch.object(analysis, "_object_scores", side_effect=views):
                    self.assertFalse(analysis.cat_faces(image, [face], [cat]))
        with patch.object(analysis, "_object_scores", return_value=clear) as score:
            self.assertEqual(analysis.cat_faces(image, [face], [cat]), {0: face.box})
            self.assertEqual(
                [call.args[0].shape[:2] for call in score.call_args_list], [(80, 80), (100, 100)]
            )

    def test_large_cat_face_needs_agreement_on_the_center_and_no_person(self) -> None:
        analysis = Analyzer(Path("missing-models"))
        image = Image.new("RGB", (1600, 1200))
        cat = Region("cat", (0.1, 0.1, 0.8, 0.8), CAT_MODEL)
        face = Region("person", (0.3, 0.3, 0.3, 0.4), FACE_ONLY_MODEL)
        center = np.array([[0.5, 0.5, 0.9, 0.9]])
        clear = (center, np.array([0.94]), np.array([0.1]))
        weak = (center, np.array([0.72]), np.array([0.1]))
        person = (center, np.array([0.91]), np.array([0.4]))
        # A weak tight crop also needs both pixel-averaged source views to pass.
        for source in ([clear, weak], [weak, clear, clear, clear]):
            scores = [*source, clear, clear, clear]
            with patch.object(analysis, "_object_scores", side_effect=scores) as score:
                self.assertEqual(analysis.cat_faces(image, [face], [cat]), {0: face.box})
                sizes = [c.args[0].shape[0] for c in score.call_args_list]
                self.assertTrue(sizes[-3] < sizes[-2] < sizes[-1] < sizes[0] < sizes[1])
            for i, original in enumerate(scores):
                for veto in [person, weak] if original is clear else [person]:
                    disputed = scores.copy()
                    disputed[i] = veto
                    with patch.object(analysis, "_object_scores", side_effect=disputed):
                        self.assertFalse(analysis.cat_faces(image, [face], [cat]))
        # A separation may be the only trace of a review. Neither a disputed
        # source nor the surrounding cat alone can overrule it.
        for views in ([clear, weak], [weak, clear], [clear, clear, weak, clear, clear]):
            with patch.object(analysis, "_object_scores", side_effect=views):
                self.assertFalse(analysis.cat_faces(image, [face], [cat], {0}))
        for head in (None, (0.12, 0.18, 0.25, 0.3)):
            with (
                patch.object(analysis, "_object_scores", return_value=clear),
                patch("worker.inference.CatHeadFinder.detect", return_value=head),
            ):
                self.assertFalse(analysis.cat_faces(image, [face], [cat], {0}))
        small_face = replace(face, box=(0.3, 0.3, 0.05, 0.08))
        with patch.object(analysis, "_object_scores", side_effect=[clear, weak]):
            self.assertFalse(analysis.cat_faces(image, [small_face], [cat]))

    def test_weak_tight_crop_rechecks_detail_lost_to_point_sampling(self) -> None:
        analysis = Analyzer(Path("missing-models"))
        # Every third column is white. At 3:1 reduction, sampling the middle
        # column loses the stripes entirely. Averaging keeps their brightness.
        pixels = np.zeros((1536, 1536, 3), dtype=np.uint8)
        pixels[:, ::3] = 255
        image = Image.fromarray(pixels)
        face = Region("person", (0.125, 0.125, 0.75, 0.75), FACE_ONLY_MODEL)
        cat = Region("cat", (0.0, 0.0, 1.0, 1.0), CAT_MODEL)
        center = np.array([[0.5, 0.5, 0.9, 0.9]])
        clear = (center, np.array([0.94]), np.array([0.1]))
        weak = (center, np.array([0.72]), np.array([0.1]))
        with patch.object(analysis, "_object_scores", side_effect=[weak] + [clear] * 6) as score:
            self.assertEqual(analysis.cat_faces(image, [face], [cat]), {0: face.box})
            averaged = score.call_args_list[2].args[0]
            self.assertTrue(np.all(averaged == 85))

    def test_only_automatic_enclosed_faces_are_checked(self) -> None:
        analysis = Analyzer(Path("missing-models"))
        image = Image.new("RGB", (320, 200))
        cat = Region("cat", (0.1, 0.1, 0.8, 0.8), CAT_MODEL)
        face = Region("person", (0.5, 0.3, 0.2, 0.4), PERSON_MODEL)
        self.assertFalse(analysis.cat_faces(image, [face], [replace(cat, model="manual")]))
        self.assertFalse(
            analysis.cat_faces(
                image,
                [
                    replace(face, model="manual"),
                    replace(face, model=BODY_MODEL),
                    replace(face, box=(0.71, 0.3, 0.2, 0.4)),
                ],
                [cat],
            )
        )

    def test_false_face_does_not_hide_the_body_of_someone_holding_a_cat(self) -> None:
        analysis = Analyzer(Path("missing-models"))
        face = Region("person", (0.5, 0.3, 0.2, 0.4), PERSON_MODEL, np.ones(128, np.float32))
        body = (0.15, 0.02, 0.7, 0.95)
        cat = (0.3, 0.1, 0.6, 0.8)
        with (
            patch.object(analysis, "_faces", return_value=[face]),
            patch.object(analysis, "_bodies", return_value=[body]),
            patch.object(analysis, "_cats", return_value=[cat]),
            patch.object(analysis, "_cat_vector", return_value=None),
            patch.object(analysis, "_cat_face", return_value=True),
        ):
            person, kept = analysis.regions(Image.new("RGB", (320, 200)))
        self.assertEqual(person, Region("person", body, BODY_MODEL))
        self.assertEqual(kept.box, cat)
        self.assertIsNone(kept.cat_head)  # Group head checks need the restored body too.

    def test_reviews_never_choose_between_competing_faces(self) -> None:
        left = Region("person", (0.1, 0.1, 0.2, 0.3), FACE_ONLY_MODEL)
        right = replace(left, box=(0.24, 0.1, 0.2, 0.3))
        broad = replace(left, box=(0.1, 0.1, 0.34, 0.3))
        self.assertEqual(match_faces([left, right], [broad]), {})
        self.assertEqual(match_faces([broad], [left, right]), {})
        # A drawing around both people can't claim either, or veto a clear old face.
        drawing = replace(broad, model="manual")
        self.assertEqual(match_faces([left, right], [drawing, right]), {1: 1})

    def test_a_smaller_face_with_usable_landmarks_still_disputes_a_drawing(self) -> None:
        analysis = Analyzer(Path("missing-models"))
        photo = Image.new("RGB", (160, 160))
        drawing = Region("person", (0.0, 0.0, 1.0, 1.0), "manual")
        # Different views pick up overlapping heads, one in front of the other.
        rear = np.array(
            [[30, 30, 100, 100, 55, 60, 105, 60, 80, 80, 60, 105, 100, 105, 0.95]], np.float32
        )
        front = np.array(
            [[70, 70, 65, 65, 85, 90, 120, 90, 103, 105, 90, 120, 115, 120, 0.86]], np.float32
        )
        views = iter([(False, rear), (True, front)])
        with patch.object(analysis, "_face_views", return_value=views):
            self.assertEqual(analysis.recognize_drawing(photo, drawing, []), (None, True))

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
        self.assertEqual(analysis.recover_faces(photo, [weak, body], skip={0}), [weak, body])


@unittest.skipUnless(os.environ.get("STILLROOM_MODEL_SMOKE") == "1", "requires the pinned models")
class RealFaceRecoveryTest(unittest.TestCase):
    def setUp(self) -> None:
        self.analysis = Analyzer(
            Path(os.environ.get("STILLROOM_TEST_MODEL_DIR", str(models.MODEL_DIR)))
        )
        with Image.open(FIXTURES / "astronaut.jpg") as image:
            self.portrait = image.copy()
        (self.reference,) = self.analysis._faces(self.portrait)

    def test_smaller_pass_restores_a_close_up_without_repeating_the_other_face(self) -> None:
        # YuNet finds only the inset at 1280, but both faces at 640.
        photo = self.portrait.crop((144, 40, 304, 200)).resize((1280, 1280))
        photo.paste(self.portrait.resize((320, 320)))
        small, large = sorted(self.analysis.people(photo), key=lambda r: r.box[2])
        self.assertLess(small.box[2], 0.1)
        self.assertGreater(large.box[2], 0.5)
        self.assert_matches_reference(large)

        kept, added = self.analysis.retry_faces(photo, [small])
        self.assert_same_region(kept, small)
        self.assertEqual(added.box, large.box)
        self.assert_matches_reference(added)
        drawing = Region("person", large.box, "manual")
        kept, manual = self.analysis.retry_faces(photo, [small, drawing])
        self.assert_same_region(kept, small)
        self.assertEqual(manual, drawing)

    def test_whole_photo_turns_find_both_faces_inside_one_old_body(self) -> None:
        # The upright passes see neither face at the smaller size and weak
        # copies at the larger size. One shared body crop can't recover a pair.
        for side in (180, 256, 512):
            with self.subTest(side=side):
                tile = self.portrait.resize((side, side))
                photo = Image.new("RGB", (2 * side, side))
                photo.paste(tile.transpose(Image.Transpose.ROTATE_270))
                photo.paste(tile.transpose(Image.Transpose.ROTATE_90), (side, 0))
                left, right = sorted(self.analysis.people(photo), key=lambda r: r.box[0])
                self.assert_matches_reference(left)
                self.assert_matches_reference(right)
                x, y, w, h = self.reference.box
                for face, cx, cy in (
                    (left, (1 - y - h / 2) / 2, x + w / 2),
                    (right, (1 + y + h / 2) / 2, 1 - x - w / 2),
                ):
                    fx, fy, fw, fh = face.box
                    self.assertAlmostEqual(fx + fw / 2, cx, delta=0.03)
                    self.assertAlmostEqual(fy + fh / 2, cy, delta=0.03)
                body = Region("person", (0.0, 0.0, 1.0, 1.0), BODY_MODEL)
                self.assertEqual(match_faces([left, right], [body, left]), {0: 1})

    def test_drawn_face_supplies_evidence_but_a_pair_in_one_drawing_is_ambiguous(self) -> None:
        drawing = Region("person", self.reference.box, "manual")
        vector, conflict = self.analysis.recognize_drawing(self.portrait, drawing, [])
        self.assertFalse(conflict)
        self.assert_matches_reference(replace(self.reference, embedding=vector))
        pair = Image.new("RGB", (1024, 512))
        pair.paste(self.portrait)
        pair.paste(self.portrait.transpose(Image.Transpose.FLIP_LEFT_RIGHT), (512, 0))
        wide = replace(drawing, box=(0.02, 0.02, 0.94, 0.96))
        self.assertEqual(self.analysis.recognize_drawing(pair, wide, []), (None, True))
        self.assertEqual(
            self.analysis.recognize_drawing(Image.new("RGB", pair.size), wide, []), (None, False)
        )

    def test_retries_small_and_low_confidence_faces(self) -> None:
        small = Image.new("RGB", (640, 480), "#303030")
        small.paste(self.portrait.resize((144, 144)), (15, 100))
        dark = ImageEnhance.Brightness(self.portrait).enhance(0.07)
        for photo in (small, dark):
            with self.subTest(size=photo.size):
                (weak,) = self.analysis._faces(photo)
                self.assertIsNone(weak.embedding)
                (face,) = self.analysis.recover_faces(photo, [replace(weak, model=PERSON_MODEL)])
                self.assert_matches_reference(face)
        (unchanged,) = self.analysis.recover_faces(self.portrait, [self.reference])
        self.assert_same_region(unchanged, self.reference)

    def test_dim_face_needs_agreeing_alignments(self) -> None:
        missing = replace(self.reference, model=FACE_ONLY_MODEL, embedding=None)
        dim = ImageEnhance.Brightness(self.portrait).enhance(0.05)
        (face,) = self.analysis.recover_faces(dim, [missing])
        self.assert_matches_reference(face)
        disagreement = cycle(np.eye(3, dtype=np.float32))
        with patch.object(self.analysis, "_face_vector", side_effect=disagreement):
            self.assertEqual(self.analysis.recover_faces(dim, [missing]), [missing])

    def test_tilted_faces_in_either_direction_keep_their_saved_box(self) -> None:
        missing = replace(self.reference, model=FACE_ONLY_MODEL, embedding=None)
        for angle in (-50, 50, -130, 140):
            with self.subTest(angle=angle):
                photo = self.tilted_portrait(angle)
                (face,) = self.analysis.recover_faces(photo, [missing])
                self.assert_matches_reference(face)
                self.assertEqual(face.box, missing.box)
                claimed = replace(missing, model="manual")
                self.assertEqual(
                    self.analysis.recover_faces(photo, [missing, claimed]), [missing, claimed]
                )

    def test_weak_quarter_turn_hit_is_recovered_on_upload_and_retry(self) -> None:
        width, height = self.portrait.size
        photo = Image.new("RGB", (2 * width, height))
        photo.paste(self.portrait)
        photo.paste(self.tilted_portrait(-130), (width, 0))
        x, y, w, h = self.reference.box
        saved = replace(self.reference, box=(x / 2, y, w / 2, h))

        people = self.analysis.people(photo)
        self.assertEqual(len(people), 2)
        upright, turned = sorted(people, key=lambda face: face.box[0])
        self.assertEqual(match_faces([upright], [saved]), {0: 0})
        self.assert_matches_reference(upright)
        self.assert_matches_reference(turned)
        self.assertGreater(turned.box[0], 0.5)

        kept, added = self.analysis.retry_faces(photo, [saved])
        self.assert_same_region(kept, saved)
        self.assert_matches_reference(added)
        self.assertEqual(added.box, turned.box)
        drawing = Region("person", (0.5, 0.0, 0.5, 1.0), "manual")
        kept, manual = self.analysis.retry_faces(photo, [saved, drawing])
        self.assert_same_region(kept, saved)
        self.assertEqual(manual, drawing)

    def test_upscaling_does_not_make_a_tiny_face_usable(self) -> None:
        missing = replace(self.reference, model=FACE_ONLY_MODEL, embedding=None)
        tiny = self.portrait.resize((80, 80))
        self.assertEqual(self.analysis.recover_faces(tiny, [missing]), [missing])

    def test_sideways_face_maps_back_to_original_body_and_respects_claims(self) -> None:
        photo = Image.new("RGB", (640, 768), "#303030")
        photo.paste(self.portrait.transpose(Image.Transpose.ROTATE_270), (0, 0))
        body = Region("person", (0.0, 0.0, 1.0, 1.0), BODY_MODEL)
        (face,) = self.analysis.recover_faces(photo, [body])
        self.assert_matches_reference(face)
        x, y, w, h = self.reference.box
        expected_x = (1 - y - h / 2) * self.portrait.height / photo.width
        expected_y = (x + w / 2) * self.portrait.width / photo.height
        fx, fy, fw, fh = face.box
        self.assertAlmostEqual(fx + fw / 2, expected_x, delta=0.03)
        self.assertAlmostEqual(fy + fh / 2, expected_y, delta=0.03)
        manual = Region("person", face.box, "manual")
        self.assertEqual(self.analysis.recover_faces(photo, [body, manual]), [body, manual])

    def test_body_only_yolox_detection_recovers_a_face_on_upload(self) -> None:
        photo = Image.new("RGB", (640, 480), "#303030")
        dim = ImageEnhance.Brightness(self.portrait.resize((128, 128))).enhance(0.12)
        photo.paste(dim, (1, 3))
        self.assertEqual(self.analysis._faces(photo), [])
        (face,) = self.analysis.regions(photo)
        self.assert_matches_reference(face)
        self.assertLess(face.box[2] * photo.width, 30)  # Return the face, not the body box.

    def test_a_later_view_of_a_tiny_rival_vetoes_body_recovery(self) -> None:
        body = Region("person", (0.0, 0.0, 1.0, 1.0), BODY_MODEL)
        primary = self.portrait.resize((320, 320))
        tiny = self.portrait.resize((102, 102))
        for lead, rival, position in (
            # The fast upright win must still check a mirror-only detection in a later turn.
            (primary, Image.Transpose.ROTATE_90, (448, 288)),
            # A stable sideways win must still check the final half-turn.
            (primary.transpose(Image.Transpose.ROTATE_270), Image.Transpose.ROTATE_180, (480, 96)),
        ):
            with self.subTest(rival=rival):
                photo = Image.new("RGB", (640, 480), "#303030")
                photo.paste(lead, (12, 12))
                (face,) = self.analysis.recover_faces(photo, [body])
                self.assert_matches_reference(face)
                photo.paste(tiny.transpose(rival), position)
                self.assertEqual(self.analysis.recover_faces(photo, [body]), [body])

    def test_ambiguous_body_or_already_claimed_face_is_not_recovered(self) -> None:
        group = Image.new("RGB", (1024, 512))
        group.paste(self.portrait, (0, 0))
        group.paste(self.portrait.transpose(Image.Transpose.FLIP_LEFT_RIGHT), (512, 0))
        ambiguous = Region("person", (0.02, 0.02, 0.94, 0.96), BODY_MODEL)
        self.assertEqual(self.analysis.recover_faces(group, [ambiguous]), [ambiguous])

        body = Region("person", (0.02, 0.02, 0.9, 0.96), BODY_MODEL)
        manual = Region("person", self.reference.box, "manual")
        face_only = replace(self.reference, model=FACE_ONLY_MODEL, embedding=None)
        other_body = replace(body, box=(0.1, 0.1, 0.6, 0.8))
        for claimed in (manual, self.reference, face_only, other_body):
            with self.subTest(model=claimed.model):
                unchanged, missed = self.analysis.recover_faces(
                    self.portrait, [claimed, body], skip={0}
                )
                self.assert_same_region(unchanged, claimed)
                self.assertEqual(missed, body)

    def tilted_portrait(self, angle: int) -> Image.Image:
        x, y, w, h = self.reference.box
        center = (x + w / 2) * self.portrait.width, (y + h / 2) * self.portrait.height
        return self.portrait.rotate(angle, Image.Resampling.BICUBIC, center=center)

    def assert_same_region(self, actual: Region, expected: Region) -> None:
        self.assertEqual(replace(actual, embedding=None), replace(expected, embedding=None))
        np.testing.assert_array_equal(actual.embedding, expected.embedding, strict=True)

    def assert_matches_reference(self, face: Region) -> None:
        self.assertEqual(face.model, PERSON_MODEL)
        assert face.embedding is not None and self.reference.embedding is not None
        self.assertEqual(face.embedding.shape, (128,))
        self.assertAlmostEqual(float(np.linalg.norm(face.embedding)), 1.0, delta=1e-4)
        self.assertGreater(float(face.embedding @ self.reference.embedding), 0.60)
