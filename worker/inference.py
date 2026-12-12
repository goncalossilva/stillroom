"""CPU encoders and detectors for normalized photo derivatives and theme queries."""

import math
from dataclasses import dataclass
from functools import cached_property
from pathlib import Path

import cv2
import litert_lm
import numpy as np
import onnxruntime as ort
from numpy.typing import NDArray
from PIL import Image

from . import models

Vector = NDArray[np.float32]
Box = tuple[float, float, float, float]

EMBEDDING_SIZE = 768
CPU_THREADS = 2
PERSON_MODEL = "yunet23-sface21:v1"
CAT_MODEL = "yolox22-pet-small-9dd4c91:v1"
BODY_MODEL = "yolox22-person:v1"


@dataclass(frozen=True)
class Region:
    kind: str
    box: Box
    model: str
    embedding: Vector | None = None


def normalized(value: np.ndarray) -> Vector:
    vector = np.asarray(value, dtype="<f4").reshape(-1)
    norm = float(np.linalg.norm(vector))
    if not math.isfinite(norm) or norm < 1e-8:
        raise ValueError("non-finite or empty model output")
    return np.asarray(vector / norm, dtype="<f4")


def theme_score(text: Vector, image: Vector) -> float:
    return float(text @ image)


def bounded_box(x: float, y: float, w: float, h: float, width: int, height: int) -> Box:
    left, top = max(0.0, min(1.0, x / width)), max(0.0, min(1.0, y / height))
    right, bottom = min(1.0, (x + w) / width), min(1.0, (y + h) / height)
    return left, top, max(0.0, right - left), max(0.0, bottom - top)


class Analyzer:
    version = "embeddinggemma2-440m:catalog-v1"

    def __init__(self, root: Path):
        self.root = root
        self.opts = ort.SessionOptions()
        self.opts.intra_op_num_threads = CPU_THREADS
        self.opts.inter_op_num_threads = 1
        self.opts.add_session_config_entry("session.intra_op.allow_spinning", "0")
        cv2.setNumThreads(CPU_THREADS)

    def image_vector(self, source: Path) -> Vector:
        # Use the upright JPEG derivative; LiteRT-LM handles decoding, resizing and patchification.
        return self._embed(litert_lm.Content.ImageFile(str(source)))

    def release_image_models(self) -> None:
        for name in ("pet", "yolox", "yunet", "sface"):
            self.__dict__.pop(name, None)

    def text_vector(self, prompt: str) -> Vector:
        # Themes retrieve images: only the text query gets the model's SearchQuery prefix.
        return self._embed(f"task: search result | query: {prompt.strip()}")

    def regions(self, image: Image.Image) -> list[Region]:
        rgb = np.asarray(image)
        faces = self._faces(rgb)
        result = list(faces)
        for category, box in self._objects(rgb):
            x, y, w, h = box
            if category == 0:
                # Prefer the aligned face region for naming; do not ask twice about one person.
                if not any(
                    x <= fx + fw / 2 <= x + w and y <= fy + fh / 2 <= y + h
                    for fx, fy, fw, fh in (face.box for face in faces)
                ):
                    result.append(Region("person", box, BODY_MODEL))
            else:
                # A cut-off / frame-filling detection may be only a head. Keep it manual.
                iw, ih = image.size
                usable = (
                    x > 0.01
                    and y > 0.01
                    and x + w < 0.99
                    and y + h < 0.99
                    and w * h < 0.65
                    and min(w * iw, h * ih) >= 48
                )
                vector = None
                if usable:
                    crop = image.crop(
                        (int(x * iw), int(y * ih), int((x + w) * iw), int((y + h) * ih))
                    )
                    pixels = (
                        np.asarray(crop.resize((224, 224), Image.Resampling.BILINEAR), "f") / 255
                    )
                    pixels -= np.asarray([0.485, 0.456, 0.406], "f")
                    pixels /= np.asarray([0.229, 0.224, 0.225], "f")
                    tensor = pixels.transpose(2, 0, 1)[None]
                    vector = normalized(self.pet.run(["embedding"], {"input": tensor})[0])
                result.append(Region("cat", box, CAT_MODEL, vector))
        return result

    def _objects(self, rgb: np.ndarray) -> list[tuple[int, Box]]:
        height, width = rgb.shape[:2]
        ratio = 640 / max(height, width)
        scaled = cv2.resize(rgb, (max(1, int(width * ratio)), max(1, int(height * ratio))))
        padded = np.full((640, 640, 3), 114, np.float32)
        padded[: scaled.shape[0], : scaled.shape[1]] = scaled
        tensor = padded.transpose(2, 0, 1)[None]
        pred = self.yolox.run(["output"], {"images": tensor})[0][0]
        grids, strides = self.anchors
        center = (pred[:, :2] + grids) * strides
        sides = np.exp(pred[:, 2:4]) * strides
        boxes = np.concatenate((center - sides / 2, sides), axis=1) / ratio
        classes = np.argmax(pred[:, 5:], axis=1)
        scores = pred[:, 4] * pred[:, 5:].max(axis=1)
        result: list[tuple[int, Box]] = []
        for category in (0, 15):  # COCO person / cat
            mask = (classes == category) & (scores > 0.35)
            group = boxes[mask]
            for i in cv2.dnn.NMSBoxes(group.tolist(), scores[mask].tolist(), 0.35, 0.5):
                x, y, w, h = group[i].tolist()
                box = bounded_box(x, y, w, h, width, height)
                if min(box[2:]) > 0:
                    result.append((category, box))
        return result

    def _faces(self, rgb: np.ndarray) -> list[Region]:
        # Limit the larger edge for YuNet; SFace aligns landmarks in the full raster.
        height, width = rgb.shape[:2]
        ratio = min(1.0, 1280 / max(height, width))
        size = (max(1, round(width * ratio)), max(1, round(height * ratio)))
        bgr = cv2.cvtColor(rgb, cv2.COLOR_RGB2BGR)
        self.yunet.setInputSize(size)
        _, found = self.yunet.detect(cv2.resize(bgr, size))
        result = []
        if found is not None:
            for detection in np.asarray(found).reshape(-1, 15):
                face = np.array(detection, dtype=np.float32)
                face[0:14:2] *= width / size[0]
                face[1:14:2] *= height / size[1]
                x, y, w, h = map(float, face[:4])
                box = bounded_box(x, y, w, h, width, height)
                if min(box[2:]) <= 0:
                    continue
                vector = None
                if min(w, h) >= 40 and face[-1] >= 0.9:
                    vector = normalized(self.sface.feature(self.sface.alignCrop(bgr, face)))
                result.append(Region("person", box, PERSON_MODEL, vector))
        return result

    def _embed(self, content: str | litert_lm.Content) -> Vector:
        options = litert_lm.EmbeddingOptions(
            output_size=EMBEDDING_SIZE,
            input_overflow_strategy=litert_lm.InputOverflowStrategy.CHUNK_AND_AVERAGE,
        )
        response = self.encoder.compute_embedding(content, options)
        if len(response.embedding) != EMBEDDING_SIZE:
            raise ValueError(f"unexpected EmbeddingGemma output size: {len(response.embedding)}")
        return normalized(np.asarray(response.embedding, dtype="<f4"))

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
    def yolox(self) -> ort.InferenceSession:
        return self._session("yolox")

    @cached_property
    def yunet(self) -> cv2.FaceDetectorYN:
        return cv2.FaceDetectorYN.create(
            str(models.require_file(self.root, "yunet")), "", (320, 320), 0.8
        )

    @cached_property
    def sface(self) -> cv2.FaceRecognizerSF:
        return cv2.FaceRecognizerSF.create(str(models.require_file(self.root, "sface")), "")

    @cached_property
    def anchors(self) -> tuple[np.ndarray, np.ndarray]:
        grids, strides = [], []
        for stride in (8, 16, 32):
            n = 640 // stride
            xx, yy = np.meshgrid(np.arange(n), np.arange(n))
            grids.append(np.stack((xx, yy), axis=-1).reshape(-1, 2))
            strides.append(np.full((n * n, 1), stride))
        return np.vstack(grids), np.vstack(strides)
