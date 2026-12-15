import unittest
from unittest.mock import Mock, patch

import cv2
import numpy as np
from cv2.typing import MatLike
from PIL import Image, ImageDraw

from worker.cat_head import CatHeadFinder, _agreeing_hits, _Hit
from worker.inference import Box
from worker.tests.support import FIXTURES

BODY: Box = (0.12, 0.12, 0.79, 0.76)


def marker_photo(*centers: tuple[int, int]) -> Image.Image:
    photo = Image.new("RGB", (800, 400))
    draw = ImageDraw.Draw(photo)
    for x, y in centers:
        draw.rectangle((x - 8, y - 8, x + 8, y + 8), fill="white")
    return photo


def marker_windows(gray: MatLike, **_options: object) -> list[tuple[int, int, int, int]]:
    # Stand in for a cascade: report a square centered on each marker in the rotated ROI.
    _, _, _, centers = cv2.connectedComponentsWithStats((gray > 200).astype(np.uint8))
    return [(round(x - 24), round(y - 24), 48, 48) for x, y in centers[1:]]


class CatHeadFinderTest(unittest.TestCase):
    def test_agreeing_rotated_views_map_back_to_the_unpadded_window(self) -> None:
        def rotated_only(gray: MatLike, **options: object) -> list[tuple[int, int, int, int]]:
            # The expanded rotation has a neutral border; the upright view is black here.
            return marker_windows(gray, **options) if gray[0, 0] == 127 else []

        photo = marker_photo((568, 148))
        cascade = Mock(detectMultiScale=rotated_only)
        with patch.object(CatHeadFinder, "_cascades", (cascade, cascade)):
            hint = CatHeadFinder().locate(photo, BODY)
        self.assertIsNotNone(hint)
        assert hint is not None
        x, y, w, h = hint
        self.assertAlmostEqual(x + w / 2, 568 / 800, delta=0.005)
        self.assertAlmostEqual(y + h / 2, 148 / 400, delta=0.005)
        self.assertAlmostEqual(w, 48 / 512)
        self.assertAlmostEqual(h, 48 / 256)

    def test_abstains_when_only_one_cascade_agrees_or_two_heads_are_supported(self) -> None:
        cascade = Mock(detectMultiScale=marker_windows)
        empty = Mock(detectMultiScale=Mock(return_value=[]))
        with patch.object(CatHeadFinder, "_cascades", (cascade, empty)):
            self.assertIsNone(CatHeadFinder().locate(marker_photo((568, 148)), BODY))
        with patch.object(CatHeadFinder, "_cascades", (cascade, cascade)):
            self.assertIsNone(CatHeadFinder().locate(marker_photo((244, 148), (568, 148)), BODY))

    def test_abstains_when_cascades_agree_in_only_one_view(self) -> None:
        hits = [_Hit(120, 60, 48, a, False) for a in (0, 5, 10)]
        hits += [_Hit(121, 61, 48, a, True) for a in (-5, 0)]
        self.assertIsNone(_agreeing_hits(hits))

    def test_bundled_cascades_abstain_on_the_profile_fixture(self) -> None:
        with Image.open(FIXTURES / "cat.jpg") as photo:
            body: Box = (0.15, 0.17, 0.83, 0.82)
            self.assertIsNone(CatHeadFinder().locate(photo, body))
