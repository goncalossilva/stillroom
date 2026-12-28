"""Geometry shared by person and cat detections in upright photo coordinates."""

Box = tuple[float, float, float, float]


def box_iou(a: Box, b: Box) -> float:
    w, h = intersection_size(a, b)
    intersection = w * h
    return intersection / (a[2] * a[3] + b[2] * b[3] - intersection) if intersection else 0.0


def intersection_size(a: Box, b: Box) -> tuple[float, float]:
    ax, ay, aw, ah = a
    bx, by, bw, bh = b
    w = max(0.0, min(ax + aw, bx + bw) - max(ax, bx))
    h = max(0.0, min(ay + ah, by + bh) - max(ay, by))
    return w, h


def contains(outer: Box, inner: Box) -> bool:
    x, y, w, h = outer
    a, b, u, v = inner
    return x <= a and y <= b and a + u <= x + w and b + v <= y + h


def inside(box: Box, region: Box) -> bool:
    """Whether the center of the box lies inside the region."""
    x, y = position_in_body(box, region)
    return 0 <= x <= 1 and 0 <= y <= 1


def position_in_body(part: Box, body: Box) -> tuple[float, float]:
    x, y, w, h = body
    px, py, pw, ph = part
    return (px + pw / 2 - x) / w, (py + ph / 2 - y) / h
