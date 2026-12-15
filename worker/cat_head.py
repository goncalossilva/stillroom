"""Conservative cat face hints for cover crops, not subject recognition."""

from __future__ import annotations

from collections.abc import Iterator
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


class CatHeadFinder:
    def locate(self, image: Image.Image, body: Box) -> Box | None:
        """Return an unpadded face window in upright source coordinates, or abstain."""
        x, y, w, h = body
        if not (0 <= x < x + w <= 1.000000001 and 0 <= y < y + h <= 1.000000001):
            return None
        scale = min(1.0, 512 / image.width, 960 / image.height)
        width, height = max(1, round(image.width * scale)), max(1, round(image.height * scale))
        body_side = min(w * width, h * height)
        min_side = max(26, ceil(0.20 * body_side))
        if body_side < 0.95 * min_side:
            return None

        # Provide context around the detection, but only accept centers inside the body.
        pad = max(4, round(0.10 * body_side))
        left, top = max(0, floor(x * width) - pad), max(0, floor(y * height) - pad)
        right = min(width, ceil((x + w) * width) + pad)
        bottom = min(height, ceil((y + h) * height) + pad)
        rgb = cv2.resize(np.asarray(image), (width, height), interpolation=cv2.INTER_AREA)
        gray = cv2.cvtColor(rgb[top:bottom, left:right], cv2.COLOR_RGB2GRAY)
        hits = _agreeing_hits(
            [
                hit
                for hit in self._windows(gray, min_side)
                if x * width <= hit.x + left <= (x + w) * width
                and y * height <= hit.y + top <= (y + h) * height
                and hit.side <= 1.22 * body_side
            ]
        )
        if hits is None:
            return None

        cx = median(hit.x for hit in hits) + left
        cy = median(hit.y for hit in hits) + top
        half = median(hit.side for hit in hits) / 2
        x0, y0 = max(0.0, cx - half), max(0.0, cy - half)
        x1, y1 = min(width, cx + half), min(height, cy + half)
        return x0 / width, y0 / height, (x1 - x0) / width, (y1 - y0) / height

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

    def _windows(self, gray: MatLike, min_side: int) -> Iterator[_Hit]:
        for angle in (0, -5, 5, -10, 10, -15, 15):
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


def _agreeing_hits(hits: list[_Hit]) -> list[_Hit] | None:
    def view(hit: _Hit) -> tuple[int, bool]:
        return hit.angle, hit.extended

    def same(a: _Hit, b: _Hit) -> bool:
        small, large = sorted((a.side, b.side))
        return large <= 1.65 * small and hypot(a.x - b.x, a.y - b.y) <= 0.34 * small

    best: dict[tuple[int, bool], _Hit] = {}
    for anchor in hits:
        # One vote per angle and cascade, not per overlapping detector window.
        cluster = {view(hit): hit for hit in hits if same(anchor, hit)}
        standard = {angle for angle, extended in cluster if not extended}
        extended = {angle for angle, extended in cluster if extended}
        # Require actual cross-cascade agreement in two views, not just votes
        # from different angles that happen to land near each other.
        if (
            len(cluster) > len(best)
            and len(standard & extended) >= 2
            and len(standard | extended) >= 3
        ):
            best = cluster
    if not best:
        return None

    rivals = [hit for hit in hits if not any(same(hit, ref) for ref in best.values())]
    if any(view(a) != view(b) and same(a, b) for a, b in combinations(rivals, 2)):
        return None
    return list(best.values())
