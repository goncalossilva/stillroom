import unittest
from collections.abc import Iterable, Iterator
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import Mock, patch

import cv2
import numpy as np
from cv2.typing import MatLike
from PIL import Image, ImageDraw

from worker.boxes import Box
from worker.cat_head import CatHeadFinder, _agreeing_hits, _Hit
from worker.tests.support import FIXTURES

BODY: Box = (0.12, 0.12, 0.79, 0.76)


def marker_photo(*centers: tuple[int, int]) -> Image.Image:
    photo = Image.new("RGB", (800, 400))
    draw = ImageDraw.Draw(photo)
    for x, y in centers:
        draw.rectangle((x - 8, y - 8, x + 8, y + 8), fill="white")
    return photo


def marker_windows(
    gray: MatLike, side: int = 48, **_options: object
) -> list[tuple[int, int, int, int]]:
    # Stand in for a cascade: report a square centered on each marker in the rotated ROI.
    _, _, _, centers = cv2.connectedComponentsWithStats((gray > 200).astype(np.uint8))
    return [(round(x - side / 2), round(y - side / 2), side, side) for x, y in centers[1:]]


class CatHeadFinderTest(unittest.TestCase):
    def test_agreeing_rotated_views_map_back_to_the_unpadded_window(self) -> None:
        def rotated_only(gray: MatLike, **_options: object) -> list[tuple[int, int, int, int]]:
            # The expanded rotation has a neutral border; the upright view is black here.
            return marker_windows(gray, 64) if gray[0, 0] == 127 else []

        photo = marker_photo((568, 148))
        cascade = Mock(detectMultiScale=rotated_only)
        with patch.object(CatHeadFinder, "_cascades", (cascade, cascade)):
            hint = CatHeadFinder().locate(photo, BODY)
        self.assertIsNotNone(hint)
        assert hint is not None
        x, y, w, h = hint
        self.assertAlmostEqual(x + w / 2, 568 / 800, delta=0.005)
        self.assertAlmostEqual(y + h / 2, 148 / 400, delta=0.005)
        self.assertAlmostEqual(w, 64 / 512)
        self.assertAlmostEqual(h, 64 / 256)

    def test_tilted_head_maps_back_to_the_far_end_of_the_body(self) -> None:
        photo = marker_photo()
        ImageDraw.Draw(photo).line((526, 106, 610, 190), fill="#404040", width=9)

        def level_eyes(gray: MatLike, **_options: object) -> list[tuple[int, int, int, int]]:
            # Only the contrast pass near 45° can see a bright, horizontal marker.
            y, x = np.nonzero(gray > 200)
            if not len(x) or np.ptp(x) < 3 * np.ptp(y):
                return []
            return marker_windows(gray)

        cascade = Mock(detectMultiScale=level_eyes)
        finder = CatHeadFinder()
        with patch.object(CatHeadFinder, "_cascades", (cascade, cascade)):
            self.assertIsNone(finder.detect(photo, BODY))
            head = finder.locate(photo, BODY)
            assert head is not None
            self.assertAlmostEqual(head[0] + head[2] / 2, 568 / 800, delta=0.005)
            self.assertAlmostEqual(head[1] + head[3] / 2, 148 / 400, delta=0.005)

    def test_turns_cannot_pool_weak_votes_or_hide_a_later_rival(self) -> None:
        votes = {43, 45, 47, 88, 90, 92}

        def windows(_gray: MatLike, _side: int, angles: Iterable[int]) -> Iterator[_Hit]:
            for angle in angles:
                if angle in votes:
                    for extended in (False, True):
                        yield _Hit(160 if angle > 0 else 60, 60, 48, angle, extended)

        finder = CatHeadFinder()
        photo = marker_photo()
        with patch.object(finder, "_windows", windows):
            self.assertIsNone(finder.locate(photo, BODY))
            votes.update({41, 49})
            self.assertIsNotNone(finder.locate(photo, BODY))
            votes.add(-135)
            self.assertIsNone(finder.locate(photo, BODY))

    def test_between_turns_a_small_head_needs_two_matching_images_and_cat_evidence(self) -> None:
        photo = marker_photo()
        thumb = Path(self.enterContext(TemporaryDirectory())) / "thumb.jpg"
        photo.resize((512, 256)).save(thumb)
        center = 150

        def windows(_gray: MatLike, _side: int, angles: Iterable[int]) -> Iterator[_Hit]:
            nonlocal center
            for angle in angles:
                if -23 <= angle <= -13:
                    for extended in (False, True):
                        yield _Hit(center, 60, 30, angle, extended)

        def confirm(_head: Box, needs_evidence: bool) -> bool:
            self.assertTrue(needs_evidence)
            nonlocal center
            center = 60  # A second cat appears in the thumbnail instead.
            return True

        finder = CatHeadFinder()
        with patch.object(finder, "_windows", windows):
            self.assertIsNone(finder.locate(photo, BODY, verify=lambda *_: True))
            self.assertIsNone(finder.locate(photo, BODY, thumbnail=thumb, verify=lambda *_: False))
            head = finder.locate(photo, BODY, thumbnail=thumb, verify=lambda *_: True)
            assert head is not None
            self.assertAlmostEqual(head[2], 30 / 288)
            self.assertIsNone(finder.locate(photo, BODY, thumbnail=thumb, verify=confirm))

    def test_a_verified_face_can_contain_its_muzzle_but_not_a_second_face(self) -> None:
        photo = marker_photo()
        rival_y = 120

        def windows(_gray: MatLike, _side: int, angles: Iterable[int]) -> Iterator[_Hit]:
            for angle in angles:
                for extended in (False, True):
                    yield _Hit(160, 90, 120, angle, extended)
                if abs(angle) <= 5:
                    # One noisy vote protrudes; the median muzzle is fully inside.
                    yield _Hit(160, rival_y, 50, angle, False)
                    if angle == 0:
                        yield _Hit(160, rival_y + 7, 50, angle, True)

        finder = CatHeadFinder()
        with patch.object(finder, "_windows", windows):
            self.assertIsNone(finder.detect(photo, BODY))
            self.assertIsNone(finder.locate(photo, BODY, verify=lambda *_: False))
            head = finder.locate(photo, BODY, verify=lambda _, needs_evidence: needs_evidence)
            assert head is not None
            self.assertAlmostEqual(head[2], 120 / 512)
            rival_y = 130
            self.assertIsNone(finder.locate(photo, BODY, verify=lambda *_: True))

    def test_contrast_pass_recovers_a_dark_face_and_expands_only_a_nested_muzzle(self) -> None:
        photo = marker_photo((568, 148))
        dark = photo.point(lambda value: value // 4)
        cascade = Mock(detectMultiScale=marker_windows)
        finder = CatHeadFinder()
        with patch.object(CatHeadFinder, "_cascades", (cascade, cascade)):
            # The dim marker only shows up after equalization. On the brighter version
            # the same pixel window at the first scale covers just the muzzle.
            head = finder.locate(dark, BODY)
            assert head is not None
            x, y, w, h = head
            self.assertAlmostEqual(x + w / 2, 568 / 800, delta=0.005)
            self.assertAlmostEqual(y + h / 2, 148 / 400, delta=0.005)
            self.assertGreater(w, 0.15)
            self.assertEqual(finder.locate(photo, BODY), head)
            muzzle: Box = (0.67, 0.33, 0.09, 0.18)
            self.assertEqual(finder.locate(dark, BODY, previous=muzzle), head)
            partial: Box = (0.73, 0.33, 0.09, 0.18)
            self.assertEqual(finder.locate(dark, BODY, previous=partial), partial)

    def test_thumbnail_can_recover_a_miss_or_expand_only_a_matching_muzzle(self) -> None:
        source = marker_photo()
        thumb = Path(self.enterContext(TemporaryDirectory())) / "thumb.jpg"
        dark = marker_photo((568, 148)).point(lambda value: value // 4)
        dark.thumbnail((512, 512), Image.Resampling.LANCZOS)
        dark.save(thumb, quality=84)
        cascade = Mock(detectMultiScale=marker_windows)
        finder = CatHeadFinder()
        with patch.object(CatHeadFinder, "_cascades", (cascade, cascade)):
            head = finder.locate(source, BODY, thumbnail=thumb)
            assert head is not None
            self.assertAlmostEqual(head[0] + head[2] / 2, 568 / 800, delta=0.005)
            muzzle: Box = (0.67, 0.33, 0.09, 0.18)
            other: Box = (0.25, 0.33, 0.09, 0.18)
            self.assertEqual(finder.locate(source, BODY, previous=muzzle, thumbnail=thumb), head)
            self.assertEqual(finder.locate(source, BODY, previous=other, thumbnail=thumb), other)
            thumb.unlink()
            self.assertEqual(finder.locate(source, BODY, previous=head, thumbnail=thumb), head)

    def test_contrast_alone_cannot_promote_a_small_feature_to_a_head(self) -> None:
        def small(gray: MatLike, **_options: object) -> list[tuple[int, int, int, int]]:
            return marker_windows(gray, 28)

        dark = marker_photo((568, 148)).point(lambda value: value // 4)
        cascade = Mock(detectMultiScale=small)
        with patch.object(CatHeadFinder, "_cascades", (cascade, cascade)):
            self.assertIsNone(CatHeadFinder().locate(dark, BODY))

    def test_abstains_when_only_one_cascade_agrees_or_two_heads_are_supported(self) -> None:
        cascade = Mock(detectMultiScale=marker_windows)
        empty = Mock(detectMultiScale=Mock(return_value=[]))
        with patch.object(CatHeadFinder, "_cascades", (cascade, empty)):
            self.assertIsNone(CatHeadFinder().locate(marker_photo((568, 148)), BODY))

        def loses_one_head(gray: MatLike, **_options: object) -> list[tuple[int, int, int, int]]:
            markers = marker_windows(gray)
            return markers[:1] if gray.shape[1] < 320 else markers

        ambiguous = Mock(detectMultiScale=loses_one_head)
        with patch.object(CatHeadFinder, "_cascades", (ambiguous, ambiguous)):
            photo = marker_photo((244, 148), (568, 148))
            self.assertIsNone(CatHeadFinder().locate(photo, BODY, thumbnail=Path("unused")))
            self.assertIsNone(CatHeadFinder().locate(photo, BODY, fallback=(0.2, 0.2, 0.2, 0.4)))

    def test_abstains_when_cascades_agree_in_only_one_view(self) -> None:
        hits = [_Hit(120, 60, 48, a, False) for a in (0, 5, 10)]
        hits += [_Hit(121, 61, 48, a, True) for a in (-5, 0)]
        self.assertIsNone(_agreeing_hits(hits))

    def test_closer_contrast_views_require_stronger_agreement(self) -> None:
        hits = [_Hit(120, 60, 48, a, ext) for a in (-2, 0, 2) for ext in (False, True)]
        self.assertIsNotNone(_agreeing_hits(hits))
        self.assertIsNone(_agreeing_hits(hits, recover=True))

    def test_bundled_cascades_abstain_on_the_profile_fixture(self) -> None:
        with Image.open(FIXTURES / "cat.jpg") as photo:
            body: Box = (0.15, 0.17, 0.83, 0.82)
            finder = CatHeadFinder()
            self.assertIsNone(finder.locate(photo, body))
            face: Box = (0.16, 0.19, 0.22, 0.28)
            self.assertEqual(finder.locate(photo, body, fallback=face), face)
