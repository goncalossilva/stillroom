"""Shared orientations and crop geometry for face recovery."""

from math import ceil

import cv2
import numpy as np
from cv2.typing import MatLike

QUARTER_TURNS = (0, 90, -90, 180)
FACE_ANGLES = (*QUARTER_TURNS, 45, -45, 135, -135)


def rotated_crop(
    image: MatLike,
    angle: int,
    center: tuple[float, float],
    *,
    size: tuple[int, int] | None = None,
    scale: float = 1.0,
) -> tuple[MatLike, MatLike]:
    """Center the rotated view and return the transform back to the original crop."""
    transform = np.asarray(cv2.getRotationMatrix2D(center, angle, scale), dtype=np.float64)
    if size is None:
        # A head can be at either end of the body. Keep the whole crop in view.
        h, w = image.shape[:2]
        cos, sin = abs(transform[0, 0]), abs(transform[0, 1])
        size = ceil(w * cos + h * sin), ceil(w * sin + h * cos)
    transform[:, 2] += (size[0] / 2 - center[0], size[1] / 2 - center[1])
    view = cv2.warpAffine(image, transform, size, borderValue=(127, 127, 127))
    return view, cv2.invertAffineTransform(transform)
