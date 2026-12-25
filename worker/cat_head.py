"""Cat face localization and cover-crop hints, independent of subject recognition."""

from collections.abc import Iterable, Iterator
from dataclasses import dataclass
from functools import cached_property
from itertools import combinations
from math import ceil, floor, hypot
from pathlib import Path
from statistics import median
from typing import TYPE_CHECKING

import cv2
import numpy as np
from cv2.data import haarcascades
from cv2.typing import MatLike
from PIL import Image

if TYPE_CHECKING:
    from .inference import Box


@dataclass(frozen=True)
class _Hit:
    x: float
    y: float
    side: float
    angle: int
    extended: bool


@dataclass(frozen=True)
class _Scan:
    head: Box | None = None
    ambiguous: bool = False


class CatHeadFinder:
    def detect(self, image: Image.Image, body: Box) -> Box | None:
        """Require a fresh cascade match, never a saved hint or framing fallback."""
        return self._scan(np.asarray(image), body, recover=False).head

    def locate(
        self,
        image: Image.Image,
        body: Box,
        *,
        previous: Box | None = None,
        fallback: Box | None = None,
        thumbnail: Path | None = None,
    ) -> Box | None:
        """Return an unpadded face window in upright source coordinates, or abstain."""
        x, y, w, h = body
        if not (0 <= x < x + w <= 1.000000001 and 0 <= y < y + h <= 1.000000001):
            return None
        if previous is not None and not small_head(previous, body):
            return previous

        rgb = np.asarray(image)
        head = previous
        if head is None:
            primary = self._scan(rgb, body, recover=False)
            if primary.ambiguous:
                return None  # Losing sight of a second head at a smaller scale proves nothing.
            head = primary.head
            if head is not None and not small_head(head, body):
                return head

        # Dark fur can hide the face or leave only a muzzle-sized detection.
        secondary = self._scan(rgb, body, recover=True)
        if secondary.ambiguous:
            return head
        larger = secondary.head
        if thumbnail is not None and (larger is None or small_head(larger, body)):
            # The importer resamples before JPEG encoding. Run both passes independently
            # on those pixels, never pooling votes across the two images.
            with Image.open(thumbnail) as thumb:
                larger = self.locate(thumb, body)
        if larger is None or small_head(larger, body):
            return head if head is not None else fallback
        if head is not None:
            # Only expand a hint if the larger face contains the entire original window.
            x, y, w, h = head
            a, b, u, v = larger
            if not (a <= x and b <= y and x + w <= a + u and y + h <= b + v):
                return head
        return larger

    def _scan(self, source: MatLike, body: Box, *, recover: bool) -> _Scan:
        x, y, w, h = body
        source_height, source_width = source.shape[:2]
        max_width, max_height = (288, 540) if recover else (512, 960)
        scale = min(1.0, max_width / source_width, max_height / source_height)
        width, height = max(1, round(source_width * scale)), max(1, round(source_height * scale))
        body_side = min(w * width, h * height)
        min_side = max(26, ceil(0.20 * body_side))
        if body_side < 0.95 * min_side:
            return _Scan()

        # Provide context around the detection, but only accept centers inside the body.
        pad = max(4, round(0.10 * body_side))
        left, top = max(0, floor(x * width) - pad), max(0, floor(y * height) - pad)
        right = min(width, ceil((x + w) * width) + pad)
        bottom = min(height, ceil((y + h) * height) + pad)
        rgb = cv2.resize(source, (width, height), interpolation=cv2.INTER_AREA)
        gray = cv2.cvtColor(rgb[top:bottom, left:right], cv2.COLOR_RGB2GRAY)
        if recover:
            gray = cv2.equalizeHist(gray)
        angles = range(-10, 11, 2) if recover else (0, -5, 5, -10, 10, -15, 15)
        windows = [
            hit
            for hit in self._windows(gray, min_side, angles)
            if x * width <= hit.x + left <= (x + w) * width
            and y * height <= hit.y + top <= (y + h) * height
            and hit.side <= 1.22 * body_side
        ]
        hits = _agreeing_hits(windows, recover=recover)
        if not hits:
            return _Scan()
        rivals = [hit for hit in windows if not any(_same(hit, ref) for ref in hits)]
        if any(_view(a) != _view(b) and _same(a, b) for a, b in combinations(rivals, 2)):
            return _Scan(ambiguous=True)

        cx = median(hit.x for hit in hits) + left
        cy = median(hit.y for hit in hits) + top
        half = median(hit.side for hit in hits) / 2
        x0, y0 = max(0.0, cx - half), max(0.0, cy - half)
        x1, y1 = min(width, cx + half), min(height, cy + half)
        return _Scan((x0 / width, y0 / height, (x1 - x0) / width, (y1 - y0) / height))

    @cached_property
    def _cascades(self) -> tuple[cv2.CascadeClassifier, ...]:
        root = Path(haarcascades)
        classifiers = tuple(
            cv2.CascadeClassifier(str(root / f"haarcascade_frontalcatface{suffix}.xml"))
            for suffix in ("", "_extended")
        )
        if any(classifier.empty() for classifier in classifiers):
            raise RuntimeError("OpenCV frontal cat face cascades are unavailable")
        return classifiers

    def _windows(self, gray: MatLike, min_side: int, angles: Iterable[int]) -> Iterator[_Hit]:
        for angle in angles:
            view, inverse = _rotated(gray, angle)
            for index, classifier in enumerate(self._cascades):
                for x, y, w, h in classifier.detectMultiScale(
                    view, scaleFactor=1.05, minNeighbors=3, minSize=(min_side, min_side)
                ):
                    cx, cy = x + w / 2, y + h / 2
                    if inverse is not None:
                        cx, cy = inverse @ [cx, cy, 1.0]
                    yield _Hit(float(cx), float(cy), float(w), angle, index == 1)


def _rotated(gray: MatLike, angle: int) -> tuple[MatLike, MatLike | None]:
    if angle == 0:
        return gray, None
    h, w = gray.shape
    transform = np.asarray(cv2.getRotationMatrix2D((w / 2, h / 2), angle, 1.0), dtype=np.float64)
    cos, sin = abs(transform[0, 0]), abs(transform[0, 1])
    rw, rh = ceil(w * cos + h * sin), ceil(w * sin + h * cos)
    transform[:, 2] += ((rw - w) / 2, (rh - h) / 2)
    view = cv2.warpAffine(gray, transform, (rw, rh), borderValue=127)
    return view, cv2.invertAffineTransform(transform)


def small_head(head: Box, body: Box) -> bool:
    # A cascade window is square in pixels. Compare against the shorter body axis.
    return max(head[2] / body[2], head[3] / body[3]) < 0.30


def _view(hit: _Hit) -> tuple[int, bool]:
    return hit.angle, hit.extended


def _same(a: _Hit, b: _Hit) -> bool:
    small, large = sorted((a.side, b.side))
    return large <= 1.65 * small and hypot(a.x - b.x, a.y - b.y) <= 0.34 * small


def _agreeing_hits(hits: list[_Hit], *, recover: bool = False) -> list[_Hit] | None:
    # The smaller steps in the contrast pass give more similar views. Require both
    # more distinct angles and more angles where the two cascades agree.
    angles, paired = (5, 3) if recover else (3, 2)
    best: dict[tuple[int, bool], _Hit] = {}
    for anchor in hits:
        # One vote per angle and cascade, not per overlapping detector window.
        cluster = {_view(hit): hit for hit in hits if _same(anchor, hit)}
        standard = {angle for angle, extended in cluster if not extended}
        extended = {angle for angle, extended in cluster if extended}
        # Require both cascades to agree in the same views, not just nearby angles.
        if (
            len(cluster) > len(best)
            and len(standard & extended) >= paired
            and len(standard | extended) >= angles
        ):
            best = cluster
    return list(best.values()) or None
