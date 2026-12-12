"""Reconcile a read-only photo tree, then publish verified disappearances in one transaction."""

import errno
import hashlib
import os
import sqlite3
import stat
import subprocess
import sys
import time
from dataclasses import dataclass
from datetime import datetime
from pathlib import Path
from typing import BinaryIO

import numpy as np
import pillow_heif
from PIL import Image, ImageOps

from .models import atomic_output

EXTENSIONS = {".jpg", ".jpeg", ".png", ".heif", ".heic"}
MAX_PIXELS = 64_000_000
MAX_BYTES = 256 * 1024 * 1024
pillow_heif.register_heif_opener()


class UnsafeScan(RuntimeError):
    """The library could not be enumerated authoritatively; never publish removals."""


class BadImage(ValueError):
    """One stable file is corrupt, unsupported, or exceeds a configured bound."""


@dataclass
class Scan:
    seen: int = 0
    indexed: int = 0
    deferred: int = 0
    invalid: int = 0
    missing: int = 0


def reconcile(db: sqlite3.Connection, root: Path, data: Path, settle: float) -> Scan:
    root, data = root.resolve(strict=True), data.resolve(strict=True)
    if not root.is_dir() or data.is_relative_to(root) or root.is_relative_to(data):
        raise UnsafeScan("the photo and data directories must exist and must not overlap")
    started = root.stat()
    identity = mount_identity(root)
    previous = db.execute("SELECT identity FROM worker_mount WHERE slot=1").fetchone()
    adopting_marker = previous is not None and previous[0] != identity
    if adopting_marker:
        if not (previous[0].startswith("root:") and identity.startswith("marker:")):
            raise UnsafeScan("library identity changed; refusing to scan a different mount")
        verify_originals(db, root)

    report = Scan()
    pinned = previous is not None
    waited = False
    traversed = False
    db.execute("DROP TABLE IF EXISTS temp.worker_seen")
    db.execute("CREATE TEMP TABLE worker_seen(path TEXT PRIMARY KEY)")

    def fail(exc: OSError) -> None:
        raise UnsafeScan(f"cannot enumerate library: {exc}") from exc

    for directory, _, names, fd in os.fwalk(root, follow_symlinks=False, onerror=fail):
        if not traversed:
            if not os.path.samestat(started, os.fstat(fd)):
                raise UnsafeScan("root replaced before enumeration")
            traversed = True
        for name in names:
            if Path(name).suffix.lower() not in EXTENSIONS:
                continue
            relative = (Path(directory) / name).relative_to(root).as_posix()
            before = os.stat(name, dir_fd=fd, follow_symlinks=False)
            if not stat.S_ISREG(before.st_mode):
                continue
            report.seen += 1
            with db:
                db.execute("INSERT INTO worker_seen VALUES (?)", (relative,))
            remaining = settle - (time.time() - before.st_mtime)
            if settle and remaining > 0:
                if waited or remaining > settle + 1:
                    report.deferred += 1
                    continue
                # A freshly mounted/test library need not wait for a whole scheduler interval.
                time.sleep(remaining)
                waited = True
                current = os.stat(name, dir_fd=fd, follow_symlinks=False)
                if signature(current) != signature(before):
                    report.deferred += 1
                    continue
            try:
                changed = import_file(db, data, fd, name, relative, before)
            except BadImage as exc:
                print(f"Skipping {relative!r}: {exc}", file=sys.stderr)
                report.invalid += 1
                with db:
                    db.execute("DELETE FROM worker_seen WHERE path=?", (relative,))
            else:
                report.indexed += changed
                if not pinned:
                    with db:
                        db.execute("INSERT INTO worker_mount VALUES (1, ?)", (identity,))
                    pinned = True

    empty_verified = report.seen == 0 and (
        identity.startswith("marker:") or (pinned and local_filesystem(root))
    )
    if (
        not traversed
        or not os.path.samestat(started, root.stat())
        or mount_identity(root) != identity
    ):
        raise UnsafeScan("library changed during enumeration")
    if not report.seen:
        if not empty_verified:
            if not db.execute("SELECT 1 FROM photos LIMIT 1").fetchone():
                return report  # Empty first launch: no changes or mount identity to pin.
            raise UnsafeScan(
                "empty unverified mount; availability preserved (configure LIBRARY_MARKER)"
            )
    elif report.seen == report.invalid + report.deferred:
        raise UnsafeScan("unfinished or unreadable photo library; availability preserved")
    if report.deferred:
        # A rename may temporarily look like a removal and an unfinished addition.
        return report

    with db:
        report.missing = db.execute("DELETE FROM paths WHERE path NOT IN worker_seen").rowcount
        if adopting_marker:
            if report.missing:
                raise UnsafeScan("library changed while adopting its marker")
            db.execute("UPDATE worker_mount SET identity=? WHERE slot=1", (identity,))
        db.execute(
            """UPDATE photos SET available=0 WHERE available
               AND id NOT IN (SELECT photo_id FROM paths)"""
        )
    # Leave content IDs, reviews and vectors intact; rediscovery regenerates these two files.
    for (digest,) in db.execute("SELECT id FROM photos WHERE NOT available"):
        if len(digest) == 64 and all(c in "0123456789abcdef" for c in digest):
            for path in artifact_paths(data, digest):
                path.unlink(missing_ok=True)
    return report


def artifact_paths(data: Path, digest: str) -> tuple[Path, Path]:
    relative = Path(digest[:2]) / (digest + ".jpg")
    return data / "thumbs" / relative, data / "sources" / relative


def mount_identity(root: Path) -> str:
    marker = os.environ.get("LIBRARY_MARKER")
    if marker:
        fd = os.open(root / ".stillroom-library-id", os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        with os.fdopen(fd, "rb") as f:
            if (
                not stat.S_ISREG(os.fstat(f.fileno()).st_mode)
                or f.read(512).decode().strip() != marker
            ):
                raise UnsafeScan("expected .stillroom-library-id marker not present")
        return "marker:" + marker
    info = root.stat()
    return f"root:{info.st_dev}:{info.st_ino}"


def verify_originals(db: sqlite3.Connection, root: Path) -> None:
    """Before trusting a new marker, check each original without relying on cached metadata."""
    expected = dict(db.execute("SELECT path, photo_id FROM paths"))
    for directory, _, names, fd in os.fwalk(root, follow_symlinks=False):
        for name in names:
            relative = (Path(directory) / name).relative_to(root).as_posix()
            digest = expected.pop(relative, None)
            if digest is None:
                continue
            before = os.stat(name, dir_fd=fd, follow_symlinks=False)
            if not stat.S_ISREG(before.st_mode) or before.st_size > MAX_BYTES:
                raise UnsafeScan("marked library does not match the catalog")
            handle = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=fd)
            with os.fdopen(handle, "rb") as f:
                if not os.path.samestat(before, os.fstat(handle)):
                    raise UnsafeScan("file changed while verifying the library")
                if hashlib.file_digest(f, "sha256").hexdigest() != digest:
                    raise UnsafeScan("marked library does not match the catalog")
    if expected:
        raise UnsafeScan("marked library is missing indexed photos")


def local_filesystem(root: Path) -> bool:
    """A stable inode alone does not distinguish an empty remote share from an outage."""
    if sys.platform == "linux":
        device = root.stat().st_dev
        devnum = f"{os.major(device)}:{os.minor(device)}"
        native = {"ext2", "ext3", "ext4", "xfs", "btrfs", "f2fs", "zfs", "tmpfs", "vfat", "exfat"}
        try:
            with Path("/proc/self/mountinfo").open(encoding="utf-8", errors="replace") as mounts:
                for mount in mounts:
                    before, _, after = mount.partition(" - ")
                    fields = after.split()
                    if before.split()[2:3] == [devnum] and fields:
                        return fields[0] in native
        except OSError:
            return False
    elif sys.platform == "darwin":
        # BSD df exits unsuccessfully when the requested filesystem fails its type filter.
        try:
            result = subprocess.run(
                ["/bin/df", "-nP", "-T", "apfs,hfs,exfat,msdos,ufs", str(root)],
                capture_output=True,
                check=False,
                timeout=5,
            )
            return result.returncode == 0 and bool(result.stdout.strip())
        except (OSError, subprocess.TimeoutExpired):
            return False
    return False


def signature(info: os.stat_result) -> tuple[int, int, int, int]:
    return info.st_size, info.st_mtime_ns, info.st_ctime_ns, info.st_ino


def import_file(
    db: sqlite3.Connection, data: Path, fd: int, name: str, relative: str, before: os.stat_result
) -> bool:
    fingerprint = signature(before)
    row = db.execute(
        """SELECT t.size, t.mtime_ns, t.ctime_ns, t.inode, p.thumb, p.source
           FROM paths t JOIN photos p ON p.id=t.photo_id WHERE t.path=?""",
        (relative,),
    ).fetchone()
    if row and tuple(row[:4]) == fingerprint and all(Path(p).is_file() for p in row[4:]):
        return False
    if before.st_size > MAX_BYTES:
        raise BadImage("image exceeds 256 MiB")
    handle = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=fd)
    with os.fdopen(handle, "rb") as f:
        if signature(os.fstat(handle)) != fingerprint:
            raise UnsafeScan("file changed while opening; retry next scan")
        digest = hashlib.file_digest(f, "sha256").hexdigest()
        thumb, source = artifact_paths(data, digest)
        known = db.execute("SELECT thumb,source FROM photos WHERE id=?", (digest,)).fetchone()
        metadata = None
        if known != (str(thumb), str(source)) or not thumb.is_file() or not source.is_file():
            f.seek(0)
            metadata = derive(f, thumb, source)
        if signature(os.stat(name, dir_fd=fd, follow_symlinks=False)) != fingerprint:
            raise UnsafeScan("file changed during import; retry next scan")
    with db:
        if metadata:
            db.execute(
                """INSERT INTO photos(id,width,height,captured_at,thumb,source) VALUES (?,?,?,?,?,?)
                   ON CONFLICT(id) DO UPDATE SET thumb=excluded.thumb,source=excluded.source""",
                (digest, *metadata, str(thumb), str(source)),
            )
        db.execute("UPDATE photos SET available=1 WHERE id=? AND available=0", (digest,))
        db.execute(
            """INSERT INTO paths(path,photo_id,size,mtime_ns,ctime_ns,inode) VALUES (?,?,?,?,?,?)
               ON CONFLICT(path) DO UPDATE SET photo_id=excluded.photo_id, size=excluded.size,
                 mtime_ns=excluded.mtime_ns, ctime_ns=excluded.ctime_ns, inode=excluded.inode""",
            (relative, digest, *fingerprint),
        )
    return True


def derive(f: BinaryIO, thumb: Path, source: Path) -> tuple[int, int, str | None]:
    try:
        with Image.open(f, formats=["JPEG", "PNG", "HEIF"]) as original:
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
    except (OSError, ValueError, SyntaxError, Image.DecompressionBombError) as exc:
        # An actual I/O error (e.g. EIO/ESTALE on NFS) is a scan failure, not a bad photograph.
        if isinstance(exc, OSError) and exc.errno not in (None, errno.EINVAL):
            raise
        raise BadImage(str(exc)) from exc

    rgb.info.clear()
    with atomic_output(source) as out:
        rgb.save(out, "JPEG", quality=90)
    rgb.thumbnail((512, 512), Image.Resampling.LANCZOS)
    with atomic_output(thumb) as out:
        rgb.save(out, "JPEG", quality=84)
    return width, height, taken_at


def captured(exif: Image.Exif) -> str | None:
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
