"""Cat face localization and cover-crop hints, independent of subject recognition."""

from collections.abc import Callable, Iterable, Iterator
from dataclasses import dataclass
from functools import cached_property
from math import ceil, floor, hypot
from pathlib import Path
from statistics import median

import cv2
import numpy as np
from cv2.data import haarcascades
from cv2.typing import MatLike
from PIL import Image

from .boxes import Box, box_iou, contains
from .rotation import FACE_ANGLES, rotated_crop

# Interleave the 45° turns without sharing votes between orientations.
INTERMEDIATE_TURNS = tuple(turn + 22 for turn in FACE_ANGLES)

# Check ownership, requiring independent cat evidence for uncertain windows.
VerifyHead = Callable[[Box, bool], bool]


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
        verify: VerifyHead | None = None,
    ) -> Box | None:
        """Return an unpadded face window in upright source coordinates, or abstain."""
        x, y, w, h = body
        if not (0 <= x < x + w <= 1.000000001 and 0 <= y < y + h <= 1.000000001):
            return None
        if previous is not None and not small_head(previous, body):
            return previous

        rgb = np.asarray(image)
        upright = self._upright(rgb, body, previous, verify)
        head = upright.head
        if upright.ambiguous or (head is not None and not small_head(head, body)):
            return head
        if fallback is not None:
            return head or fallback  # A verified face already supplies a location.

        sources = [rgb]
        if thumbnail is not None:
            # The importer resamples before JPEG encoding. Give those pixels both
            # upright passes before trying more orientations on either image.
            with Image.open(thumbnail) as thumb:
                sources.append(np.asarray(thumb))
            retry = self._upright(sources[-1], body, None, verify)
            if retry.ambiguous:
                return head
            if retry.head is not None and not small_head(retry.head, body):
                return _expand(head, retry.head).head

        # Use the smaller, stricter contrast pass for full-circle recovery.
        for source in sources:
            turned = self._scan(source, body, recover=True, turns=FACE_ANGLES[1:], verify=verify)
            if turned.ambiguous:
                return head
            if turned.head is not None and not small_head(turned.head, body):
                return _expand(head, turned.head).head
        if verify is not None:
            candidate = self._intermediate(sources, body, verify)
            if candidate is not None and (head is None or not small_head(candidate, body)):
                return _expand(head, candidate).head
        return head

    def _intermediate(self, sources: list[MatLike], body: Box, verify: VerifyHead) -> Box | None:
        # Near the edge of a turn, neither cascade may see enough level views.
        # Require independent cat evidence. A small window could be just a muzzle,
        # so both the source and thumbnail must independently locate it too.
        small = None
        for source in sources:
            scan = self._scan(source, body, recover=True, turns=INTERMEDIATE_TURNS, verify=verify)
            if scan.ambiguous:
                return None
            if scan.head is None:
                continue
            if small is not None:
                return scan.head if box_iou(small, scan.head) >= 0.5 else None
            if not small_head(scan.head, body):
                return scan.head
            small = scan.head
        return None

    def _upright(
        self, rgb: MatLike, body: Box, previous: Box | None, verify: VerifyHead | None
    ) -> _Scan:
        head = previous
        if head is None:
            primary = self._scan(rgb, body, recover=False, verify=verify)
            head = primary.head
            if primary.ambiguous or (head is not None and not small_head(head, body)):
                return primary

        # Dark fur can hide the face or leave only a muzzle-sized detection.
        secondary = self._scan(rgb, body, recover=True, verify=verify)
        if secondary.head is None or small_head(secondary.head, body):
            return _Scan(head, secondary.ambiguous)
        return _expand(head, secondary.head)

    def _scan(
        self,
        source: MatLike,
        body: Box,
        *,
        recover: bool,
        turns: tuple[int, ...] = (0,),
        verify: VerifyHead | None = None,
    ) -> _Scan:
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
        offsets = range(-10, 11, 2) if recover else (0, -5, 5, -10, 10, -15, 15)
        windows: list[_Hit] = []
        hits: list[_Hit] = []
        for turn in turns:
            angles = (turn + offset for offset in offsets)
            group = [
                hit
                for hit in self._windows(gray, min_side, angles)
                if x * width <= hit.x + left <= (x + w) * width
                and y * height <= hit.y + top <= (y + h) * height
                and hit.side <= 1.22 * body_side
            ]
            agreed = _agreeing_hits(group, recover=recover)
            # At the intermediate turns we verify candidates independently, so
            # only qualifying orientations compete. Keep every competing window
            # within those turns, and retain the stricter veto on the first pass.
            if agreed or turns != INTERMEDIATE_TURNS:
                windows.extend(group)
            if agreed and len(agreed) > len(hits):
                hits = agreed
        if not hits:
            return _Scan()
        window = _window(hits)
        u, v, side, _ = window
        x0, y0 = max(0.0, left + u), max(0.0, top + v)
        x1, y1 = min(width, left + u + side), min(height, top + v + side)
        head = (x0 / width, y0 / height, (x1 - x0) / width, (y1 - y0) / height)

        # A much smaller window entirely inside a verified face can be its muzzle.
        # Compare median windows: individual rotation votes jitter at the edges.
        rivals = [hit for hit in windows if not any(_same(hit, ref) for ref in hits)]
        nested = False
        for anchor in rivals:
            cluster = {_view(hit): hit for hit in rivals if _same(anchor, hit)}
            if len(cluster) < 2:
                continue
            rival = _window(list(cluster.values()))
            if verify is None or rival[2] > side / 2 or not contains(window, rival):
                return _Scan(ambiguous=True)
            nested = True
        # A window on a neighboring subject is a miss, not a reason to stop
        # before a different scale or rotation can find this cat's own face.
        if verify is not None and not verify(head, nested or turns == INTERMEDIATE_TURNS):
            return _Scan(ambiguous=nested)
        return _Scan(head)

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
    return rotated_crop(gray, angle, (w / 2, h / 2))


def _expand(head: Box | None, larger: Box) -> _Scan:
    # A conflicting face is not a miss to retry at another angle.
    if head is not None and not contains(larger, head):
        return _Scan(head, ambiguous=True)
    return _Scan(larger)


def small_head(head: Box, body: Box) -> bool:
    # A cascade window is square in pixels. Compare against the shorter body axis.
    return max(head[2] / body[2], head[3] / body[3]) < 0.30


def _window(hits: list[_Hit]) -> Box:
    side = median(hit.side for hit in hits)
    x = median(hit.x for hit in hits) - side / 2
    y = median(hit.y for hit in hits) - side / 2
    return x, y, side, side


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
