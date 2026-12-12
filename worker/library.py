"""Import one anonymous upload: python -m worker.library."""

import errno
import hashlib
import json
import ntpath
import os
import sqlite3
import stat
import struct
import sys
import warnings
from contextlib import closing
from datetime import datetime
from pathlib import Path
from typing import TYPE_CHECKING, BinaryIO, Literal, TypedDict
from urllib.parse import unquote

from .models import atomic_output

if TYPE_CHECKING:
    from PIL.Image import Exif

MAX_PIXELS = 64_000_000
MAX_BYTES = 256 * 1024 * 1024


class BadImage(ValueError):
    """The upload is corrupt, unsupported, or exceeds a configured bound."""


class UploadResult(TypedDict):
    status: Literal["added", "duplicate"]
    id: str


def main() -> int:
    try:
        data = Path(os.environ.get("DATA_DIR", "/data")).resolve(strict=True)
        with closing(connect(data)) as db:
            result = import_upload(db, data, sys.stdin.buffer, os.environ.get("PHOTO_NAME", ""))
        print(json.dumps(result), flush=True)
        return 0
    except BadImage:
        return 2
    except Exception:
        # Never pass parser or I/O exception details from an upload to the caller.
        print("Photo import failed", file=sys.stderr)
        return 1


def import_upload(
    db: sqlite3.Connection, data: Path, f: BinaryIO, encoded_name: str = ""
) -> UploadResult:
    info = os.fstat(f.fileno())
    if not stat.S_ISREG(info.st_mode) or not 0 < info.st_size <= MAX_BYTES:
        raise BadImage("expected a regular file of up to 256 MiB")
    f.seek(0)
    hash_ = hashlib.sha256()
    while chunk := f.read(1024 * 1024):
        hash_.update(chunk)
    digest = hash_.hexdigest()
    thumb, source = artifact_paths(data, digest)
    known = db.execute("SELECT available,thumb,source FROM photos WHERE id=?", (digest,)).fetchone()
    if known == (1, str(thumb), str(source)) and all(intact(p) for p in (thumb, source)):
        return {"status": "duplicate", "id": digest}

    f.seek(0)
    width, height, taken_at = derive(f, thumb, source)
    # The web process serializes uploads and deletes. Existing reviews, vectors and metadata
    # survive derivative repairs; a deleted photo retains only what the delete left in the row.
    with db:
        db.execute(
            """INSERT INTO photos(id,filename,width,height,captured_at,thumb,source)
               VALUES (?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET
                 available=1,thumb=excluded.thumb,source=excluded.source,
                 width=COALESCE(NULLIF(photos.width,0),excluded.width),
                 height=COALESCE(NULLIF(photos.height,0),excluded.height),
                 captured_at=COALESCE(photos.captured_at,excluded.captured_at),
                 filename=COALESCE(photos.filename,excluded.filename)""",
            (digest, filename(encoded_name), width, height, taken_at, str(thumb), str(source)),
        )
    return {"status": "added", "id": digest}


def connect(data: Path) -> sqlite3.Connection:
    # Never create an empty DB when the server migration is missing.
    db = sqlite3.connect((data / "stillroom.sqlite3").as_uri() + "?mode=rw", uri=True, timeout=15)
    db.execute("PRAGMA foreign_keys=ON")
    return db


def artifact_paths(data: Path, digest: str) -> tuple[Path, Path]:
    relative = Path(digest[:2]) / (digest + ".jpg")
    return data / "thumbs" / relative, data / "sources" / relative


def intact(path: Path) -> bool:
    try:
        info = path.stat()
    except FileNotFoundError:
        return False
    return stat.S_ISREG(info.st_mode) and info.st_size > 0


def filename(encoded: str) -> str | None:
    try:
        name = ntpath.basename(unquote(encoded, errors="strict"))
        clean = "".join(c for c in name if c.isprintable())
        clean = clean.encode()[:255].decode(errors="ignore").strip()
    except UnicodeError:
        return None
    return clean if clean not in ("", ".", "..") else None


def derive(f: BinaryIO, thumb: Path, source: Path) -> tuple[int, int, str | None]:
    import pillow_heif
    from PIL import Image, ImageOps

    pillow_heif.register_heif_opener()
    try:
        # Codec warnings can include data from the upload's metadata.
        with (
            warnings.catch_warnings(action="ignore"),
            Image.open(f, formats=["JPEG", "PNG", "HEIF"]) as original,
        ):
            width, height = original.size
            if width * height > MAX_PIXELS:
                raise BadImage("image exceeds 64 megapixels")
            exif = original.getexif()
            if exif.get(274) in (5, 6, 7, 8):
                width, height = height, width
            taken_at = captured(exif)
            original.draft("RGB", (2560, 2560))
            upright = ImageOps.exif_transpose(original)
            upright.thumbnail((2560, 2560), Image.Resampling.LANCZOS)
            if original.format == "PNG" and upright.mode == "I;16":
                # Pillow clips these samples to 255 on direct RGB conversion.
                import numpy as np

                pixels = np.asarray(upright)
                gray = (pixels >> 8).astype(np.uint8)
                transparent = upright.info.get("transparency")
                if isinstance(transparent, int):
                    gray[pixels == transparent] = 255
                rgb = Image.fromarray(gray).convert("RGB")
            elif upright.has_transparency_data:
                rgba = upright.convert("RGBA")
                rgb = Image.new("RGB", upright.size, "white")
                rgb.paste(rgba, mask=rgba.getchannel("A"))
            else:
                rgb = upright.convert("RGB")
    except BadImage:
        raise
    except (
        EOFError,
        IndexError,
        OSError,
        OverflowError,
        RuntimeError,
        SyntaxError,
        TypeError,
        ValueError,
        struct.error,
        Image.DecompressionBombError,
    ) as exc:
        if isinstance(exc, OSError) and exc.errno not in (None, errno.EINVAL):
            raise
        raise BadImage("invalid or unsupported photo") from exc

    rgb.info.clear()
    with atomic_output(source) as source_out, atomic_output(thumb) as thumb_out:
        rgb.save(source_out, "JPEG", quality=90)
        rgb.thumbnail((512, 512), Image.Resampling.LANCZOS)
        rgb.save(thumb_out, "JPEG", quality=84)
    return width, height, taken_at


def captured(exif: "Exif") -> str | None:
    # Absence is unknown: never substitute the import time or filesystem mtime.
    tags = exif.get_ifd(0x8769)
    raw = tags.get(36867) or exif.get(36867) or exif.get(306)
    offset = tags.get(36881) or exif.get(36881)
    if not isinstance(raw, str):
        return None
    try:
        stamp = datetime.strptime(raw.strip(), "%Y:%m:%d %H:%M:%S").isoformat()
        return datetime.fromisoformat(
            stamp + (offset if isinstance(offset, str) else "")
        ).isoformat()
    except ValueError:
        return None


if __name__ == "__main__":
    sys.exit(main())
