"""CPU encoders and detectors for normalized photo derivatives and theme queries."""

import math
from collections import Counter
from collections.abc import Collection, Iterator, Sequence
from dataclasses import dataclass, replace
from functools import cached_property
from itertools import combinations
from pathlib import Path

import cv2
import litert_lm
import numpy as np
import onnxruntime as ort
from cv2.typing import MatLike
from numpy.typing import NDArray
from PIL import Image

from . import models
from .cat_head import CatHeadFinder

Vector = NDArray[np.float32]
Box = tuple[float, float, float, float]

# The catalog stores little-endian float32 embeddings on every platform.
VECTOR_DTYPE = np.dtypes.Float32DType().newbyteorder("<")

EMBEDDING_SIZE = 768
CPU_THREADS = 2
PERSON_MODEL = "yunet23-sface21:v1"
FACE_ONLY_MODEL = "yunet23:v4"
# This key identifies compatible Pet Recognition Small vectors, including older YOLOX crops.
CAT_MODEL = "yolox22-pet-small-9dd4c91:v1"
BODY_MODEL = "yolox22-person:v3"
FACE_SCORE = 0.9
DETECTION_SCORE = 0.795
FACE_NMS = 0.30
SECOND_FACE_EDGE = 640
CAT_SCORE = 0.412
RF_DETR_EDGE = 384
CAT_FACE_RETRY_EDGE = 512
CAT_FACE_SCORE = 0.80
CAT_FACE_PERSON_LIMIT = 0.25


@dataclass(frozen=True)
class Region:
    kind: str
    box: Box
    model: str
    embedding: Vector | None = None
    cat_head: Box | None = None


@dataclass(frozen=True)
class _FaceHit:
    box: Box
    face: Vector
    mirrored: bool


def normalized(value: NDArray[np.generic]) -> Vector:
    vector = np.asarray(value, dtype=VECTOR_DTYPE).reshape(-1)
    norm = float(np.linalg.norm(vector))
    if not math.isfinite(norm) or norm < 1e-8:
        raise ValueError("non-finite or empty model output")
    return np.asarray(vector / norm, dtype=VECTOR_DTYPE)


def theme_score(text: Vector, image: Vector) -> float:
    return float(text @ image)


def bounded_box(x: float, y: float, w: float, h: float, width: int, height: int) -> Box:
    left, top = max(0.0, min(1.0, x / width)), max(0.0, min(1.0, y / height))
    right, bottom = min(1.0, (x + w) / width), min(1.0, (y + h) / height)
    return left, top, max(0.0, right - left), max(0.0, bottom - top)


def _imagenet_input(rgb: MatLike) -> Vector:
    pixels = rgb.astype(np.float32) / 255
    pixels -= np.asarray([0.485, 0.456, 0.406], "f")
    pixels /= np.asarray([0.229, 0.224, 0.225], "f")
    return np.ascontiguousarray(pixels.transpose(2, 0, 1)[None], dtype=np.float32)


def _intersection_size(a: Box, b: Box) -> tuple[float, float]:
    ax, ay, aw, ah = a
    bx, by, bw, bh = b
    w = max(0.0, min(ax + aw, bx + bw) - max(ax, bx))
    h = max(0.0, min(ay + ah, by + bh) - max(ay, by))
    return w, h


def _contains(outer: Box, inner: Box) -> bool:
    x, y, w, h = outer
    a, b, u, v = inner
    return x <= a and y <= b and a + u <= x + w and b + v <= y + h


def _inside(box: Box, region: Box) -> bool:
    x, y = _position_in_body(box, region)
    return 0 <= x <= 1 and 0 <= y <= 1


def _head_area(box: Box, body: Box) -> bool:
    x, y = _position_in_body(box, body)
    return 0 <= x <= 1 and -0.1 <= y <= 0.45


def _covered_by(face: Box, region: Box) -> bool:
    # A neighboring face can have its center just inside a corner of the box.
    w, h = _intersection_size(face, region)
    return w * h >= 0.75 * face[2] * face[3]


def _already_detected(box: Box, known: Region) -> bool:
    if known.model == "manual" and _inside(box, known.box):
        return True  # A drawing can cover much more than the face.
    # Use YuNet's suppression threshold between passes too, keeping the primary.
    return box_iou(box, known.box) > FACE_NMS


def box_iou(a: Box, b: Box) -> float:
    w, h = _intersection_size(a, b)
    intersection = w * h
    return intersection / (a[2] * a[3] + b[2] * b[3] - intersection) if intersection else 0.0


def _same_face(a: Box, b: Box) -> bool:
    return box_iou(a, b) >= 0.5


def match_faces(detections: list[Region], saved: list[Region]) -> dict[int, int]:
    """Map fresh people to unambiguous old faces, never to body fallbacks."""
    # An overlap large enough for suppression is a possible rival, but only a
    # tighter match can inherit a review. Require uniqueness in both directions.
    candidates = [
        (i, j)
        for i, face in enumerate(detections)
        if face.model != BODY_MODEL
        for j, old in enumerate(saved)
        if old.model.startswith("yunet") and _already_detected(face.box, old)
    ]
    current = Counter(i for i, _ in candidates)
    previous = Counter(j for _, j in candidates)
    matches = {
        i: j
        for i, j in candidates
        if current[i] == previous[j] == 1 and _same_face(detections[i].box, saved[j].box)
    }
    # A loose drawing must not displace a saved face or claim its reviews.
    drawings, _ = match_drawings(detections, saved)
    matches.update((i, j) for i, j in drawings if j is not None and not current[i])
    return matches


def match_drawings(
    detections: list[Region], saved: list[Region]
) -> tuple[list[tuple[int, int | None]], set[int]]:
    """Pair a new face with one drawing, deferring to the drawing on ambiguity."""
    drawings = [i for i, r in enumerate(saved) if r.kind == "person" and r.model == "manual"]
    matches: list[tuple[int, int | None]] = []
    conflicts: set[int] = set()
    for index, face in enumerate(detections):
        claims = []
        if face.kind == "person" and face.model != BODY_MODEL:
            claims = [i for i in drawings if _inside(face.box, saved[i].box)]
        if not claims:
            matches.append((index, None))
            continue
        i = claims[0]
        drawing = saved[i]
        if (
            len(claims) != 1
            or not _same_face(face.box, drawing.box)
            or not _covered_by(face.box, drawing.box)
            or any(
                other is not face
                and other is not drawing
                and other.kind == "person"
                and (other.model == "manual" or other.model.startswith("yunet"))
                and _inside(other.box, drawing.box)
                for other in saved + detections
            )
        ):
            conflicts.update(claims)
        else:
            matches.append((index, i))
    return matches, conflicts


def duplicate_cats(boxes: list[Box]) -> set[int]:
    """Return redundant box indices, keeping the largest crop of each cat."""
    if len(boxes) < 2:
        return set()

    def rank(i: int) -> tuple[float, Box]:
        # Break area ties by geometry, not detector order or saved region ID.
        box = boxes[i]
        return box[2] * box[3], box

    matches = [{i} for i in range(len(boxes))]
    for i, j in combinations(sorted(range(len(boxes)), key=rank), 2):
        if _same_cat(boxes[i], boxes[j]):
            matches[i].add(j)
            matches[j].add(i)

    duplicates: set[int] = set()
    for i, group in enumerate(matches):
        if len(group) < 2 or i != min(group):
            continue
        # All members must agree on the same set. A broad box can span two cats.
        if any(matches[j] != group for j in group):
            continue
        duplicates.update(group - {max(group, key=rank)})
    return duplicates


def _same_cat(box: Box, body: Box) -> bool:
    w, h = _intersection_size(box, body)
    _, _, bw, bh = body
    covered = w * h / (box[2] * box[3])
    if covered < 0.75:
        return False

    # Containment alone can hide a smaller cat in front. Apart from near copies,
    # require a crop at one end of the body, not a strip across its middle.
    if covered >= 0.95 and w >= 0.85 * bw and h >= 0.85 * bh:
        return True

    def at_end(center: float, length: float, across: float) -> bool:
        edge = min(center, 1 - center)
        # A protruding head must still span at least half the body at that end.
        if edge <= 1 / 8 and across >= 0.5:
            return True
        # A larger crop should reach the edge within 5% of its own length.
        return covered >= 0.95 and across >= 0.85 and edge <= min(1 / 3, 0.55 * length)

    x, y = _position_in_body(box, body)
    return at_end(x, box[2] / bw, h / bh) or at_end(y, box[3] / bh, w / bw)


def _position_in_body(part: Box, body: Box) -> tuple[float, float]:
    x, y, w, h = body
    px, py, pw, ph = part
    return (px + pw / 2 - x) / w, (py + ph / 2 - y) / h


def _float_tensor(value: object) -> Vector:
    # The pinned ONNX models declare dense float32 outputs, but run() can return other types.
    if not isinstance(value, np.ndarray) or value.dtype != np.float32:
        raise ValueError("expected a float32 ONNX output tensor")
    return np.asarray(value, dtype=np.float32)


def _tilted_crop(
    bgr: MatLike, center: tuple[float, float], extent: int, angle: int
) -> tuple[MatLike, MatLike]:
    # Center on the detected face, not the padded crop: it can be cut off at a photo edge.
    side = min(1024, extent)
    transform = np.asarray(cv2.getRotationMatrix2D(center, angle, side / extent), dtype=np.float64)
    transform[:, 2] += (side / 2 - center[0], side / 2 - center[1])
    crop = cv2.warpAffine(bgr, transform, (side, side), borderValue=(127, 127, 127))
    return crop, cv2.invertAffineTransform(transform)


def _recovery_box(
    face: Vector,
    angle: int,
    crop: tuple[int, int, int, int],
    size: tuple[int, int],
    inverse: MatLike | None,
) -> Box:
    # Undo rotation for ownership, but align in the detected orientation.
    left, top, right, bottom = crop
    x, y, w, h = map(float, face[:4])
    cw, ch = right - left, bottom - top
    if inverse is not None:
        # Compare face centers and sizes without inflating the box to include
        # the empty corners of a rotated rectangle. Never save this estimate.
        cx, cy = inverse @ [x + w / 2, y + h / 2, 1.0]
        scale = math.hypot(*inverse[0, :2])
        w, h = w * scale, h * scale
        x, y = cx - w / 2, cy - h / 2
    elif angle == 90:
        x, y, w, h = cw - y - h, x, h, w
    elif angle == 180:
        x, y = cw - x - w, ch - y - h
    elif angle == -90:
        x, y, w, h = y, ch - x - w, h, w
    return bounded_box(x + left, y + top, w, h, *size)


def _owns_face(person: Region, box: Box, others: list[Region]) -> bool:
    is_body = person.model == BODY_MODEL
    if is_body:
        px, py = _position_in_body(box, person.box)
        if not (0.15 <= px <= 0.85 and 0 <= py <= 0.45):
            return False
    for other in others:
        if other.model in (PERSON_MODEL, FACE_ONLY_MODEL) and _same_face(box, other.box):
            return False
        if min(other.box[2:]) <= 0:
            continue
        if other.model == "manual" and _inside(box, other.box):
            return False  # The user already marked this face.
        if is_body and other.model == BODY_MODEL and _head_area(box, other.box):
            return False  # The head could belong to either body.
    return True


def _strong_face(face: Vector) -> bool:
    return bool(face[-1] >= FACE_SCORE and min(face[2:4]) >= 40)


def _usable_recovered_face(face: Vector, width: int, height: int) -> bool:
    # Upscaling helps YuNet place the landmarks; it does not add detail for SFace.
    if face[-1] < DETECTION_SCORE or min(face[2:4]) < 20:
        return False
    x, y, w, h = face[:4]
    landmarks = face[4:14].reshape(5, 2)
    if not (
        (landmarks >= [max(x, 0), max(y, 0)]).all()
        and (landmarks < [min(x + w, width), min(y + h, height)]).all()
    ):
        return False
    right_eye, left_eye, _, right_mouth, left_mouth = landmarks
    eyes = left_eye - right_eye
    below = (right_mouth + left_mouth - right_eye - left_eye) / 2
    span_sq = float(eyes @ eyes)
    return bool(
        span_sq >= 9**2
        and (left_mouth - right_mouth) @ eyes > 0.25 * span_sq
        and eyes[0] * below[1] - eyes[1] * below[0] > 0.3 * span_sq
    )


class Analyzer:
    version = "embeddinggemma2-440m:catalog-v1"

    def __init__(self, root: Path) -> None:
        self.root = root
        self.opts = ort.SessionOptions()
        self.opts.intra_op_num_threads = CPU_THREADS
        self.opts.inter_op_num_threads = 1
        self.opts.add_session_config_entry("session.intra_op.allow_spinning", "0")
        cv2.setNumThreads(CPU_THREADS)

    def image_vector(self, jpeg: bytes) -> Vector:
        # Use the upright JPEG derivative; LiteRT-LM handles decoding, resizing and patchification.
        return self._embed(litert_lm.Content.ImageBytes(jpeg))

    def release_image_models(self) -> None:
        for name in ("pet", "rfdetr", "yolox", "yunet", "sface"):
            self.__dict__.pop(name, None)

    def text_vector(self, prompt: str) -> Vector:
        # Themes retrieve images: only the text query gets the model's SearchQuery prefix.
        return self._embed(f"task: search result | query: {prompt.strip()}")

    def regions(self, image: Image.Image, *, cats_only: bool = False) -> list[Region]:
        boxes = list(self._cats(np.asarray(image)))
        duplicates = duplicate_cats(boxes)
        cats = [
            Region("cat", box, CAT_MODEL, self._cat_vector(image, box))
            for i, box in enumerate(boxes)
            if i not in duplicates
        ]
        if cats_only:
            return cats
        people = self.people(image)
        rejected = self.cat_faces(image, people, cats)
        if rejected:
            people = [r for i, r in enumerate(people) if i not in rejected]
            bodies, head = self.cat_face_context(image, list(rejected.values()), people, cats)
            people.extend(bodies)
            if head is not None:
                cats[0] = replace(cats[0], cat_head=head)
        return people + cats

    def cat_faces(
        self,
        image: Image.Image,
        people: Sequence[Region],
        cats: Sequence[Region],
        separated: Collection[int] = (),
    ) -> dict[int, Box]:
        """Identify cat faces among the final detections, including recovered alignments."""
        rejected = {}
        for i, face in enumerate(people):
            if not face.model.startswith("yunet"):
                continue
            bodies = [c.box for c in cats if c.model == CAT_MODEL and _contains(c.box, face.box)]
            if not bodies or (i in separated and len(bodies) != 1):
                continue
            confirm_in = bodies[0] if i in separated else None
            if self._cat_face(image, face.box, confirm_in=confirm_in):
                rejected[i] = face.box
        return rejected

    def cat_face_context(
        self,
        image: Image.Image,
        rejected: Sequence[Box],
        people: Sequence[Region],
        cats: Sequence[Region],
    ) -> tuple[list[Region], Box | None]:
        # A false face may have suppressed the body of someone holding the cat.
        # Restore just that fallback, without trying to recover the same face again.
        bodies = [
            Region("person", box, BODY_MODEL)
            for box in self._bodies(np.asarray(image))
            if any(_inside(face, box) for face in rejected)
            and not any(_inside(person.box, box) for person in people)
        ]
        head = None
        # A rescan can reject the same face at slightly different coordinates. Never
        # choose between distinct heads. The cropper ignores hints in group photos.
        if rejected and len(cats) == 1 and all(_same_face(rejected[0], b) for b in rejected[1:]):
            head = CatHeadFinder().locate(image, cats[0].box, fallback=rejected[0])
        return bodies, head

    def people(self, image: Image.Image) -> list[Region]:
        faces = self._faces(image)
        people = list(faces)
        for box in self._bodies(np.asarray(image)):
            # Prefer the aligned face region for naming; do not ask twice about one person.
            if not any(_inside(face.box, box) for face in faces):
                people.append(Region("person", box, BODY_MODEL))
        return self.recover_faces(image, people)

    def retry_faces(self, image: Image.Image, known: list[Region]) -> list[Region]:
        """Retry missing alignments in place and append faces missed in any view."""
        faces = self._faces(image, known)
        skip = {i for i, face in enumerate(known) if face.model != FACE_ONLY_MODEL}
        return self.recover_faces(image, faces, skip=skip)

    def recognize_drawing(
        self, image: Image.Image, region: Region, others: list[Region]
    ) -> tuple[Vector | None, bool]:
        """Return usable evidence and distinguish competing faces from an ordinary miss."""
        if any(_inside(other.box, region.box) for other in others if other.model != BODY_MODEL):
            return None, region.kind == "person"
        if region.kind == "cat":
            return self._cat_vector(image, region.box), False
        face, conflict = self._recover_face(image, region, others)
        return (face.embedding if face else None), conflict

    def confirms_drawing(
        self, image: Image.Image, drawing: Region, detected: Region, others: list[Region]
    ) -> bool:
        """Resolve a disputed drawing only if its crop independently finds this face."""
        face, _ = self._recover_face(image, drawing, others)
        return face is not None and _same_face(face.box, detected.box)

    def recover_faces(
        self, image: Image.Image, people: list[Region], *, skip: set[int] | None = None
    ) -> list[Region]:
        """Retry missing vectors in order; skipped positions only inform ownership checks."""
        result = list(people)
        recovered: dict[int, Region] = {}
        for i, person in enumerate(people):
            if (
                (skip is not None and i in skip)
                or person.kind != "person"
                or person.embedding is not None
            ):
                continue
            if person.model == PERSON_MODEL:
                result[i] = replace(person, model=FACE_ONLY_MODEL)
            elif person.model not in (FACE_ONLY_MODEL, BODY_MODEL):
                continue
            face, _ = self._recover_face(image, person, people[:i] + people[i + 1 :])
            if face is not None:
                recovered[i] = face
        for i, face in recovered.items():
            # Independently resized crops can produce slightly different boxes for one face.
            if not any(
                i != j and _same_face(face.box, other.box) for j, other in recovered.items()
            ):
                result[i] = face
        return result

    def _recover_face(
        self, image: Image.Image, person: Region, others: list[Region]
    ) -> tuple[Region | None, bool]:
        is_body = person.model == BODY_MODEL
        width, height = image.size
        x, y, w, h = person.box
        if min(w, h) <= 0:
            return None, False
        # Unlike a detection, a drawing may contain a whole person or several
        # faces. Search inside it and check every view for competing faces.
        drawn = person.model == "manual"
        scan_all = is_body or drawn
        pad = 0.2 if scan_all else 0.8
        left = max(0, math.floor((x - pad * w) * width))
        top = max(0, math.floor((y - pad * h) * height))
        right = min(width, math.ceil((x + (1 + pad) * w) * width))
        bottom = min(height, math.ceil((y + (1 + pad) * h) * height))
        bounds = left, top, right, bottom
        if min(right - left, bottom - top) < 20:
            return None, False
        bgr = cv2.cvtColor(np.asarray(image.crop(bounds)), cv2.COLOR_RGB2BGR)
        observed: Box | None = None
        upright: _FaceHit | None = None
        alignments: list[tuple[MatLike, list[_FaceHit], bool]] = []
        angles: tuple[int, ...] = (0, 90, -90, 180)
        if not is_body:
            angles += (45, -45, 135, -135)
        for angle in angles:
            inverse = None
            if angle % 90:
                center = (x + w / 2) * width - left, (y + h / 2) * height - top
                extent = round((1 + 2 * pad) * max(w * width, h * height))
                crop, inverse = _tilted_crop(bgr, center, extent, angle)
            else:
                crop = np.ascontiguousarray(np.rot90(bgr, angle // 90)) if angle else bgr
            rh, rw = crop.shape[:2]
            hits: list[_FaceHit] = []
            for i, (mirrored, faces) in enumerate(self._face_views(crop, scan_all=scan_all)):
                matched = False
                for face in faces:
                    box = _recovery_box(face, angle, bounds, image.size, inverse)
                    if min(box[2:]) <= 0:
                        continue
                    if is_body:
                        px, py = _position_in_body(box, person.box)
                        if not (0 <= px <= 1 and -0.1 <= py <= 1):
                            continue
                    elif drawn:
                        if not _inside(box, person.box):
                            continue
                    elif not _same_face(box, person.box):
                        continue
                    # Veto competing detections before filtering by embedding quality.
                    if matched or not _owns_face(person, box, others):
                        return None, True
                    matched = True
                    # Only bodies and drawings need a crop hit to establish a reference.
                    if scan_all and observed is None:
                        observed = box
                    elif observed is not None and not _same_face(observed, box):
                        # A view can box just a fragment of the upright face. A
                        # second usable face is still a rival, even if it overlaps.
                        if (
                            upright is not None
                            and box_iou(observed, box) > FACE_NMS
                            and _covered_by(box, observed)
                            and not _usable_recovered_face(face, rw, rh)
                        ):
                            continue
                        return None, True
                    if drawn and not _covered_by(box, person.box):
                        continue  # Still a possible rival, never matching evidence.
                    if upright is None and _usable_recovered_face(face, rw, rh):
                        hits.append(_FaceHit(box, face, mirrored))
                if angle == 0 and i == 0 and hits and hits[0].face[-1] >= FACE_SCORE:
                    upright = hits[0]
                    if not scan_all:
                        vector = self._face_vector(bgr, upright.face)
                        return Region("person", upright.box, PERSON_MODEL, vector), False
            if upright is None and len(hits) >= 3:
                alignments.append((crop, hits, inverse is not None))

        # For a body or drawing even a strong upright hit is provisional until
        # every view has been checked for a second face.
        if upright is not None:
            vector = self._face_vector(bgr, upright.face)
            return Region("person", upright.box, PERSON_MODEL, vector), False
        # Mirrored views can agree even when the face is upside down. Prefer
        # the strongest orientation that passes the same consensus checks.
        if not is_body:
            alignments.sort(key=lambda group: max(hit.face[-1] for hit in group[1]), reverse=True)
        for crop, hits, tilted in alignments:
            result = self._consistent_face(crop, hits)
            if result is not None:
                if tilted and not drawn:
                    result = replace(result, box=person.box)
                return result, False
        return None, False

    def _face_views(self, crop: MatLike, *, scan_all: bool) -> Iterator[tuple[bool, Vector]]:
        height, width = crop.shape[:2]
        length = max(width, height)
        found = False
        for mirrored in (False, True):
            if mirrored and not (found or scan_all):
                break  # Only bodies and drawings need to check for mirror-only rivals.
            view = cv2.flip(crop, 1) if mirrored else crop
            for scale in (min(3.0, 384 / length), min(1.7, 224 / length), min(5.0, 576 / length)):
                interpolation = cv2.INTER_CUBIC if scale > 1 else cv2.INTER_AREA
                faces = self._face_detections(view, scale, interpolation)
                if len(faces):
                    found = True
                    if mirrored:
                        # Undo reflection and restore the eye and mouth order expected by SFace.
                        faces[:, 0] = width - faces[:, 0] - faces[:, 2]
                        points = faces[:, 4:14].reshape(-1, 5, 2)
                        points[:, :, 0] = width - 1 - points[:, :, 0]
                        points[:] = points[:, [1, 0, 2, 4, 3]]
                yield mirrored, faces

    def _consistent_face(self, crop: MatLike, hits: list[_FaceHit]) -> Region | None:
        # One vote per view: three hits necessarily cover at least two scales.
        if len(hits) < 3:
            return None
        hits.sort(key=lambda hit: -hit.face[-1])
        best = hits[0]
        opposite = next((h for h in hits if h.mirrored != best.mirrored), None)
        if best.face[-1] < 0.85 or opposite is None:
            return None
        third = next(h for h in hits[1:] if h is not opposite)
        votes = (best, opposite, third)
        if not all(_same_face(best.box, h.box) for h in votes):
            return None
        vectors = np.stack([self._face_vector(crop, h.face) for h in votes])
        if np.min(vectors @ vectors.T) < 0.70:
            return None
        return Region("person", best.box, PERSON_MODEL, normalized(vectors.mean(axis=0)))

    def _bodies(self, rgb: MatLike) -> Iterator[Box]:
        height, width = rgb.shape[:2]
        ratio = 640 / max(height, width)
        scaled = cv2.resize(rgb, (max(1, int(width * ratio)), max(1, int(height * ratio))))
        padded = np.full((640, 640, 3), 114, np.float32)
        padded[: scaled.shape[0], : scaled.shape[1]] = scaled
        tensor = padded.transpose(2, 0, 1)[None]
        pred = _float_tensor(self.yolox.run(["output"], {"images": tensor})[0])[0]
        grids, strides = self.anchors
        center = (pred[:, :2] + grids) * strides
        sides = np.exp(pred[:, 2:4]) * strides
        boxes = np.concatenate((center - sides / 2, sides), axis=1) / ratio
        scores = pred[:, 4] * pred[:, 5]  # Person is YOLOX class 0.
        mask = (np.argmax(pred[:, 5:], axis=1) == 0) & (scores > 0.35)
        people = boxes[mask]
        for i in cv2.dnn.NMSBoxes(people.tolist(), scores[mask].tolist(), 0.35, 0.5):
            x, y, w, h = people[i].tolist()
            box = bounded_box(x, y, w, h, width, height)
            if min(box[2:]) > 0:
                yield box

    def _cats(self, rgb: MatLike) -> Iterator[Box]:
        boxes, cats, _ = self._object_scores(rgb)
        for cx, cy, w, h in boxes[cats >= CAT_SCORE].tolist():
            # The square resize maps normalized coordinates directly to the original raster.
            box = bounded_box(cx - w / 2, cy - h / 2, w, h, 1, 1)
            if min(box[2:]) > 0:
                yield box

    def _cat_face(self, image: Image.Image, face: Box, *, confirm_in: Box | None = None) -> bool:
        source = self._cat_views(image, face)
        if not any(source):
            return False
        if all(source) and confirm_in is None:
            return True
        if confirm_in is not None and not all(source):
            return False  # Never overturn a separation on a disputed source crop.

        extent = max(face[2] * image.width, face[3] * image.height)
        if round(extent) < RF_DETR_EDGE or max(image.size) <= CAT_FACE_RETRY_EDGE:
            return False
        # A wider crop alone can see a cat around a genuine face. If the tight
        # view was weak, both source crops must pass with pixel averaging too.
        if not source[0] and self._cat_views(image, face, average=True) != (True, True):
            return False
        smaller = image.copy()
        smaller.thumbnail((CAT_FACE_RETRY_EDGE, CAT_FACE_RETRY_EDGE), Image.Resampling.LANCZOS)
        if self._cat_views(smaller, face, closer=True) != (True, True, True):
            return False
        if confirm_in is None:
            return True
        # Crop scores can describe the surrounding cat. Before retiring a
        # separated face, independently locate the head in the whole cat.
        head = CatHeadFinder().detect(smaller, confirm_in)
        return head is not None and box_iou(head, face) >= 0.5

    def _cat_views(
        self, image: Image.Image, face: Box, *, average: bool = False, closer: bool = False
    ) -> tuple[bool, ...]:
        """Cat evidence from tight to wide. A person in any view vetoes the entire check."""
        width, height = image.size
        x, y, w, h = face
        cx, cy = (x + w / 2) * width, (y + h / 2) * height
        extent = max(w * width, h * height)
        tight, wide = round(extent), round(1.25 * extent)
        sides = (round(extent / 1.25), tight, wide) if closer else (tight, wide)
        if sides[0] <= 0 or wide > min(width, height) or len(set(sides)) != len(sides):
            return ()
        views = []
        for side in sides:
            left = max(0, min(width - side, round(cx - side / 2)))
            top = max(0, min(height - side, round(cy - side / 2)))
            crop = image.crop((left, top, left + side, top + side))
            if average:
                crop = crop.resize((RF_DETR_EDGE, RF_DETR_EDGE), Image.Resampling.BOX)
            boxes, cats, people = self._object_scores(np.asarray(crop))
            # Only count detections covering at least half the central 30% square.
            # Follow the face center when the crop slides away from an image edge.
            center = np.array([(cx - left) / side, (cy - top) / side])
            half = boxes[:, 2:] / 2
            lo = np.maximum(boxes[:, :2] - half, center - 0.15)
            hi = np.minimum(boxes[:, :2] + half, center + 0.15)
            local = np.prod(np.maximum(hi - lo, 0), axis=1) >= 0.5 * 0.30**2
            if not np.all(people[local] < CAT_FACE_PERSON_LIMIT):
                return ()
            views.append(bool(np.any(cats[local] >= CAT_FACE_SCORE)))
        return tuple(views)

    def _object_scores(self, rgb: MatLike) -> tuple[Vector, Vector, Vector]:
        tensor = _imagenet_input(cv2.resize(rgb, (RF_DETR_EDGE, RF_DETR_EDGE)))
        dets, labels = self.rfdetr.run(["dets", "labels"], {"input": tensor})
        # RF-DETR uses independent logits and original COCO IDs (cat = 17, person = 1).
        logits = _float_tensor(labels)[0][:, [17, 1]]
        scores = np.exp(-np.logaddexp(0.0, -logits))
        return _float_tensor(dets)[0], scores[:, 0], scores[:, 1]

    def _cat_vector(self, image: Image.Image, box: Box) -> Vector | None:
        # A cut-off or frame-filling detection may be only a head. Keep it manual.
        x, y, w, h = box
        iw, ih = image.size
        if (
            x <= 0.01
            or y <= 0.01
            or x + w >= 0.99
            or y + h >= 0.99
            or w * h >= 0.65
            or min(w * iw, h * ih) < 48
        ):
            return None
        crop = image.crop((int(x * iw), int(y * ih), int((x + w) * iw), int((y + h) * ih)))
        tensor = _imagenet_input(np.asarray(crop.resize((224, 224), Image.Resampling.BILINEAR)))
        return normalized(_float_tensor(self.pet.run(["embedding"], {"input": tensor})[0]))

    def _faces(self, image: Image.Image, known: Sequence[Region] = ()) -> list[Region]:
        bgr = cv2.cvtColor(np.asarray(image), cv2.COLOR_RGB2BGR)
        # Saved faces and drawings suppress duplicates just like an earlier pass.
        faces = list(known)
        faces.extend(self._face_pass(bgr, 1280, faces))
        if max(bgr.shape[:2]) > SECOND_FACE_EDGE:
            faces.extend(self._face_pass(bgr, SECOND_FACE_EDGE, faces))
        self._add_turned_faces(image, bgr, faces, len(known))
        return faces

    def _face_pass(self, bgr: MatLike, edge: int, known: list[Region]) -> list[Region]:
        # Large faces can disappear at 1280. Align both passes in the full raster.
        height, width = bgr.shape[:2]
        result = []
        for face in self._face_detections(bgr, min(1.0, edge / max(height, width))):
            x, y, w, h = map(float, face[:4])
            box = bounded_box(x, y, w, h, width, height)
            if min(box[2:]) <= 0 or any(_already_detected(box, r) for r in known):
                continue
            if _strong_face(face):
                result.append(Region("person", box, PERSON_MODEL, self._face_vector(bgr, face)))
            else:
                result.append(Region("person", box, FACE_ONLY_MODEL))
        return result

    def _add_turned_faces(
        self, image: Image.Image, bgr: MatLike, faces: list[Region], saved: int
    ) -> None:
        # A body crop can span several people, or there may be no crop to retry.
        # YuNet can also see faces upside down, so compare both turns by score.
        candidates = sorted(self._turned_detections(bgr), key=lambda hit: -hit[1][-1])
        weak = []
        for box, face in candidates:
            overlaps = [i for i, r in enumerate(faces) if _already_detected(box, r)]
            if not _strong_face(face):
                if not overlaps and not any(_already_detected(box, r) for r in weak):
                    weak.append(Region("person", box, FACE_ONLY_MODEL))
                continue
            if not overlaps:
                faces.append(Region("person", box, PERSON_MODEL, self._face_vector(bgr, face)))
            elif len(overlaps) == 1 and overlaps[0] >= saved:
                # Improve only a weak upright hit from this scan, never a saved box.
                i = overlaps[0]
                if faces[i].embedding is None and _same_face(box, faces[i].box):
                    faces[i] = Region("person", box, PERSON_MODEL, self._face_vector(bgr, face))

        # Don't turn a lone weak sideways hit into a naming prompt or let it
        # suppress a real body. Require the usual close-up recovery to confirm it.
        if weak:
            start = len(faces)
            recovered = self.recover_faces(image, faces + weak, skip=set(range(start)))
            for hit in recovered[start:]:
                if hit.embedding is not None and not any(
                    _already_detected(hit.box, r) for r in faces
                ):
                    faces.append(hit)

    def _turned_detections(self, bgr: MatLike) -> Iterator[tuple[Box, Vector]]:
        height, width = bgr.shape[:2]
        scale = min(1.0, SECOND_FACE_EDGE / max(width, height))
        small = cv2.resize(bgr, (max(1, round(width * scale)), max(1, round(height * scale))))
        for angle in (90, -90):
            view = np.ascontiguousarray(np.rot90(small, angle // 90))
            for face in self._detect_view(view, height, width):
                if not _usable_recovered_face(face, height, width):
                    continue
                box = _recovery_box(face, angle, (0, 0, width, height), (width, height), None)
                # Restore landmark pixel centers so SFace can use the full source
                # without rotating the full raster. Keep the anatomical point order.
                xs, ys = face[4:14:2].copy(), face[5:14:2].copy()
                if angle == 90:
                    face[4:14:2], face[5:14:2] = width - 1 - ys, xs
                else:
                    face[4:14:2], face[5:14:2] = ys, height - 1 - xs
                yield box, face

    def _face_detections(
        self, bgr: MatLike, scale: float, interpolation: int = cv2.INTER_LINEAR
    ) -> Vector:
        height, width = bgr.shape[:2]
        size = (max(1, round(width * scale)), max(1, round(height * scale)))
        return self._detect_view(cv2.resize(bgr, size, interpolation=interpolation), width, height)

    def _detect_view(self, view: MatLike, width: int, height: int) -> Vector:
        # Return boxes and landmarks in source pixels in the view's orientation.
        h, w = view.shape[:2]
        self.yunet.setInputSize((w, h))
        _, found = self.yunet.detect(view)
        if found is None:
            return np.empty((0, 15), dtype=np.float32)
        faces = np.asarray(found, dtype=np.float32).reshape(-1, 15)
        faces[:, 0:14:2] *= width / w
        faces[:, 1:14:2] *= height / h
        return faces

    def _face_vector(self, bgr: MatLike, face: Vector) -> Vector:
        return normalized(self.sface.feature(self.sface.alignCrop(bgr, face)))

    def _embed(self, content: str | litert_lm.Content) -> Vector:
        options = litert_lm.EmbeddingOptions(
            output_size=EMBEDDING_SIZE,
            input_overflow_strategy=litert_lm.InputOverflowStrategy.CHUNK_AND_AVERAGE,
        )
        response = self.encoder.compute_embedding(content, options)
        if len(response.embedding) != EMBEDDING_SIZE:
            raise ValueError(f"unexpected EmbeddingGemma output size: {len(response.embedding)}")
        return normalized(np.asarray(response.embedding, dtype=VECTOR_DTYPE))

    def _session(self, key: str) -> ort.InferenceSession:
        return ort.InferenceSession(
            str(models.require_file(self.root, key)), self.opts, providers=["CPUExecutionProvider"]
        )

    @cached_property
    def encoder(self) -> litert_lm.EmbeddingEngine:
        cpu = litert_lm.Backend.CPU(thread_count=CPU_THREADS)
        return litert_lm.EmbeddingEngine(
            str(models.require_file(self.root, "embeddinggemma")),
            backend=cpu,
            vision_backend=cpu,
            cache_dir=":memory",  # Bundled weights are read-only.
            max_input_length=256,  # Fits the 140 image tokens; chunk longer theme descriptions.
        )

    @cached_property
    def pet(self) -> ort.InferenceSession:
        return self._session("pet")

    @cached_property
    def rfdetr(self) -> ort.InferenceSession:
        return self._session("rfdetr")

    @cached_property
    def yolox(self) -> ort.InferenceSession:
        return self._session("yolox")

    @cached_property
    def yunet(self) -> cv2.FaceDetectorYN:
        return cv2.FaceDetectorYN.create(
            str(models.require_file(self.root, "yunet")), "", (320, 320), DETECTION_SCORE, FACE_NMS
        )

    @cached_property
    def sface(self) -> cv2.FaceRecognizerSF:
        return cv2.FaceRecognizerSF.create(str(models.require_file(self.root, "sface")), "")

    @cached_property
    def anchors(self) -> tuple[NDArray[np.int_], NDArray[np.int_]]:
        grids, strides = [], []
        for stride in (8, 16, 32):
            n = 640 // stride
            xx, yy = np.meshgrid(np.arange(n), np.arange(n))
            grids.append(np.stack((xx, yy), axis=-1).reshape(-1, 2))
            strides.append(np.full((n * n, 1), stride))
        return np.vstack(grids, dtype=np.int_), np.vstack(strides, dtype=np.int_)
