#!/usr/bin/env python3
r"""Compare local Stillroom builds on an offline copy of the 108-photo NASA exhibit.

macOS, Python 3.11+, no third-party packages. Use comparable release builds:
  python3 tests/compare.py --rust /path/to/rust-stillroom --blood /path/to/blood-stillroom \
      --fixture /path/to/offline-nasa-copy --repo "$PWD" --scratch /path/to/scratch
Add --check-only to run parity without collecting timings. Stop exporting/copying
before passing the fixture here; include its SQLite WAL if it isn't checkpointed.
Never pass a live data directory. Trust the two binaries as local executables.

Latencies are serial loopback GETs (fresh TCP connection and full body each time),
not browser timings or load tests. Cold means no saved plan / new portrait ID,
not a cold OS file cache. CPU and peak RSS are for each serve process's whole
lifetime including readiness and warmup but excluding migration and parity.
JPEG parity checks headers and geometry, not pixel or byte identity. The
manifest authenticates upload IDs, not the re-encoded fixture derivatives.
Frame I/O is one untimed emulation; no actual device, worker, or upload is used.
"""

import argparse
import hashlib
import http.client
import json
import math
import os
import platform
import re
import shutil
import signal
import socket
import sqlite3
import stat
import subprocess
import sys
import tempfile
import time
from contextlib import closing, contextmanager, suppress
from datetime import datetime
from pathlib import Path
from statistics import mean, median
from urllib.parse import quote, urlencode, urlsplit

HOST = "127.0.0.1"
LSOF = "/usr/sbin/lsof"
DB_NAME = "stillroom.sqlite3"
MANIFEST_HASH = "0120d973cc4666bf872f50127bee82b7056cd501874b19ab112f737968ab918e"
FRAMES = ("atlas", "eagle", "orion")
WARMUP = 2
TIMEOUT = 30
MAX_BODY = 16 * 1024 * 1024


class ComparisonError(Exception):
    pass


def require(condition, message):
    if not condition:
        raise ComparisonError(message)


def sqlite(path, mode):
    db = sqlite3.connect(f"{path.as_uri()}?mode={mode}", uri=True, timeout=5)
    db.execute("PRAGMA trusted_schema=OFF")
    return closing(db)


def backup(source, destination):
    # Both paths are private. A checkpointed WAL-mode file alone can still
    # need SQLite to create local WAL/SHM sidecars while taking the backup.
    with sqlite(source, "rw") as original, sqlite(destination, "rwc") as copy:
        original.backup(copy)
        copy.execute("PRAGMA journal_mode=DELETE")


def folder(path):
    require(stat.S_ISDIR(path.lstat().st_mode), f"expected a real directory: {path}")
    return path.resolve(strict=True)


def copy_input(source, destination, limit):
    # Reject symlinks, hardlinks, and special files. Never open a path from SQLite.
    with os.fdopen(os.open(source, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as src:
        info = os.fstat(src.fileno())
        require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and 0 < info.st_size <= limit,
                f"invalid fixture file: {source}")
        with destination.open("xb") as out:
            shutil.copyfileobj(src, out)
        end = os.fstat(src.fileno())
        require((info.st_size, info.st_mtime_ns) == (end.st_size, end.st_mtime_ns),
                f"fixture changed during copy: {source}")


def relative_jpeg(photo_id, kind):
    return Path(kind, photo_id[:2], photo_id + ".jpg")


def prepare_fixture(fixture, repo, root):
    manifest = (repo.parent / "stillroom-demo" / "photos.json").read_bytes()
    require(hashlib.sha256(manifest).hexdigest() == MANIFEST_HASH, "wrong NASA manifest SHA-256")
    photos = {p["sha256"]: p["file"] for p in json.loads(manifest)}
    require(len(photos) == 108 and all(re.fullmatch(r"[0-9a-f]{64}", p) for p in photos),
            "wrong NASA manifest IDs")

    # SQLite sees only private files, even when the offline input has a WAL.
    seed = root / "seed"
    seed.mkdir()
    with tempfile.TemporaryDirectory(dir=root) as raw:
        raw = Path(raw)
        database, wal = (fixture / (DB_NAME + suffix) for suffix in ("", "-wal"))
        require(not os.path.lexists(fixture / (DB_NAME + "-journal")),
                "checkpoint the copied fixture before use (found a rollback journal)")

        def stamps():
            return [(s.st_ino, s.st_size, s.st_mtime_ns) if s else None
                    for s in (p.lstat() if os.path.lexists(p) else None for p in (database, wal))]

        before = stamps()
        copy_input(database, raw / DB_NAME, 256 << 20)
        if before[1] and before[1][1]:
            copy_input(wal, raw / wal.name, 256 << 20)
        require(stamps() == before, "SQLite fixture changed during copy; make an offline snapshot")
        backup(raw / DB_NAME, seed / DB_NAME)

    with sqlite(seed / DB_NAME, "ro") as db:
        require(db.execute("PRAGMA quick_check").fetchall() == [("ok",)], "invalid SQLite copy")
        require(db.execute("SELECT stage FROM flight_demo").fetchall() == [("ready",)],
                "expected a completed NASA exhibit (flight_demo=ready)")
        rows = db.execute("SELECT id,filename,available,embedding IS NOT NULL,thumb,source FROM photos").fetchall()
        require({r[0]: r[1] for r in rows} == photos and len(rows) == 108,
                "catalog does not exactly match the NASA exhibit photo IDs and names")
        require(all(r[2:4] == (1, 1) for r in rows), "fixture is not fully analyzed and available")
        require(db.execute("SELECT id,version FROM frames ORDER BY id").fetchall() ==
                [(frame, "Simulator") for frame in FRAMES], "expected only the three NASA simulators")
        require(db.execute("SELECT name FROM themes WHERE name IN ('Liftoff','Space Coast wildlife')"
                           " ORDER BY name").fetchall() == [("Liftoff",), ("Space Coast wildlife",)],
                "missing NASA exhibit themes")

    media = {kind: folder(fixture / kind) for kind in ("thumbs", "sources")}
    for photo_id, _, _, _, thumb, source in rows:
        for kind, stored in (("thumbs", thumb), ("sources", source)):
            relative = relative_jpeg(photo_id, kind)
            suffix = relative.parts
            require(isinstance(stored, str) and Path(stored).parts[-3:] == suffix,
                    f"unexpected {kind} path for {photo_id}")
            bucket = folder(media[kind] / suffix[1])
            dest = seed / relative
            dest.parent.mkdir(parents=True, exist_ok=True)
            copy_input(bucket / relative.name, dest, MAX_BODY)
            width, height, _ = jpeg_info(dest.read_bytes())
            require(max(width, height) <= (512 if kind == "thumbs" else 2560),
                    f"unexpected {kind} dimensions for {photo_id}")
    return seed, sorted(photos)


@contextmanager
def private_copy(root, seed, ids, repo):
    with tempfile.TemporaryDirectory(prefix="app-", dir=root) as home:
        home = Path(home)
        data = home / "data"
        data.mkdir()
        for kind in ("sources", "thumbs"):
            shutil.copytree(seed / kind, data / kind)
        backup(seed / DB_NAME, data / DB_NAME)
        with sqlite(data / DB_NAME, "rw") as db, db:
            db.executemany("UPDATE photos SET thumb=?,source=? WHERE id=?", [
                (str(data / relative_jpeg(pid, "thumbs")), str(data / relative_jpeg(pid, "sources")), pid)
                for pid in ids
            ])
            db.execute("UPDATE frames SET host=?,token='nasa-comparison-'||id,device_id=NULL", (HOST,))
        # Ship the dashboard assets if needed, but no repo .env, config, or data.
        for dirname, pattern in (("static", "**/*"), ("dist", "*.js")):
            directory = repo / dirname
            for src in directory.glob(pattern):
                if src.suffix not in {".html", ".css", ".svg", ".webp", ".woff2", ".txt", ".js"}:
                    continue
                if src.is_file() and src.resolve() == src:
                    dst = home / src.relative_to(repo)
                    dst.parent.mkdir(parents=True, exist_ok=True)
                    shutil.copyfile(src, dst)
        yield home, data / DB_NAME


def unused_port():
    with socket.socket() as sock:
        sock.bind((HOST, 0))
        return sock.getsockname()[1]


class Server:
    def __init__(self, process, port, db_path):
        self.process = process
        self.port = port
        self.db_path = db_path
        self.usage = None

    def reap(self, flags=0):
        # Popen.poll()/wait() would consume the per-process wait4 accounting.
        if self.usage is None:
            pid, status, usage = os.wait4(self.process.pid, flags)
            if pid:
                self.process.returncode = os.waitstatus_to_exitcode(status)
                self.usage = usage
        return self.usage

    def ready(self):
        deadline = time.monotonic() + TIMEOUT
        while time.monotonic() < deadline:
            require(self.reap(os.WNOHANG) is None, "serve exited before readiness")
            # Port reservation and bind aren't atomic with this CLI. Never probe a
            # listener until the OS reports that this child owns the loopback bind.
            result = subprocess.run([LSOF, "-nP", "-a", "-p", str(self.process.pid),
                                     "-iTCP", "-sTCP:LISTEN", "-Fn"],
                                    capture_output=True, text=True, timeout=5)
            listeners = {s for s in result.stdout.splitlines() if s.startswith("n")}
            if listeners:
                require(listeners == {f"n{HOST}:{self.port}"}, "child did not bind only its loopback port")
                try:
                    self.get("/up")
                    return
                except (OSError, http.client.HTTPException):
                    pass
            time.sleep(0.05)
        raise ComparisonError("serve did not become ready")

    def get(self, path, *, status=200, token=None):
        require(path.startswith("/") and not path.startswith("//"), "not a local HTTP path")
        require(self.reap(os.WNOHANG) is None, "serve exited before request")
        headers = {} if token is None else {"X-Access-Token": token}
        with closing(http.client.HTTPConnection(HOST, self.port, timeout=TIMEOUT)) as conn:
            start = time.perf_counter_ns()
            conn.request("GET", path, headers=headers)
            response = conn.getresponse()
            body = response.read(MAX_BODY + 1)
            elapsed = (time.perf_counter_ns() - start) / 1e6
        require(response.status == status and len(body) <= MAX_BODY,
                f"{path}: expected HTTP {status}, got {response.status} ({len(body)} bytes)")
        return elapsed, response.getheader("Content-Type", "").split(";", 1)[0].lower(), body

    def rss_mib(self):
        # macOS ps reports resident pages in KiB; wait4 reports the lifetime peak in bytes.
        output = subprocess.check_output(["/bin/ps", "-o", "rss=", "-p", str(self.process.pid)], timeout=5)
        return int(output) / 1024

    def stop(self):
        if self.reap(os.WNOHANG) is None:
            # Popen.send_signal() may poll/reap before sending the signal.
            with suppress(ProcessLookupError):
                os.kill(self.process.pid, signal.SIGTERM)
            deadline = time.monotonic() + 2
            while self.reap(os.WNOHANG) is None and time.monotonic() < deadline:
                time.sleep(0.025)
            if self.usage is None:
                with suppress(ProcessLookupError):
                    os.kill(self.process.pid, signal.SIGKILL)
                self.reap()


@contextmanager
def serving(binary, home, db_path):
    port = unused_port()
    data = db_path.parent
    tmp = home / "tmp"
    tmp.mkdir()
    env = {"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "HOME": str(home), "TMPDIR": str(tmp),
           "DATA_DIR": str(data), "TZ": "UTC", "APP_DEBUG": "false",
           "SERVER_HOST": HOST, "SERVER_PORT": str(port), "APP_URL": f"http://{HOST}:{port}"}
    log_path = home / "app.log"
    with log_path.open("wb") as log:
        opts = dict(cwd=home, env=env, stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT)
        child = None
        try:
            subprocess.run([binary, "migrate", "--force"], **opts, check=True, timeout=TIMEOUT)
            child = Server(subprocess.Popen([binary, "serve"], **opts), port, db_path)
            child.ready()
            yield child
        except Exception as exc:
            with log_path.open("rb") as report:
                report.seek(max(0, log_path.stat().st_size - 4000))
                detail = report.read().decode(errors="replace").strip()
            raise ComparisonError(f"{binary}: {exc}" + (f"\n{detail}" if detail else "")) from exc
        finally:
            if child is not None:
                child.stop()


def jpeg_info(body):
    require(body.startswith(b"\xff\xd8") and body.endswith(b"\xff\xd9"), "invalid JPEG start/end")
    i = 2
    sof = {0xC0, 0xC1, 0xC2, 0xC3, 0xC5, 0xC6, 0xC7, 0xC9, 0xCA, 0xCB, 0xCD, 0xCE, 0xCF}
    while i + 4 <= len(body) and body[i] == 0xFF:
        marker = body[i + 1]
        if marker == 0xFF:
            i += 1
            continue
        size = int.from_bytes(body[i + 2:i + 4], "big")
        if size < 2 or i + 2 + size > len(body) or marker in (0xDA, 0xD9):
            break
        if marker in sof and size >= 8:
            height = int.from_bytes(body[i + 5:i + 7], "big")
            width = int.from_bytes(body[i + 7:i + 9], "big")
            require(width > 0 and height > 0 and body[i + 4] == 8, "invalid JPEG dimensions or precision")
            return width, height, marker
        i += size + 2
    raise ComparisonError("JPEG has no valid frame header")


def json_body(response):
    _, mime, body = response
    require(mime == "application/json", f"expected JSON, got {mime!r}")
    return json.loads(body)


def jpeg_body(response, *, portrait=False):
    _, mime, body = response
    require(mime == "image/jpeg", f"expected JPEG, got {mime!r}")
    width, height, marker = jpeg_info(body)
    if portrait:
        require(width == height <= 320, "expected square subject portrait of at most 320 pixels")
    else:
        require(marker == 0xC0, "frame JPEG must be baseline")
    return width, height


def equal(left, right, path):
    # Keep array order, IDs, choices and text strict. Permit small differences in
    # floating-point crop/score fields without rounding away discrete counts.
    numbers = (float, int)
    if type(left) in numbers and type(right) in numbers and float in (type(left), type(right)):
        if math.isclose(left, right, rel_tol=1e-6, abs_tol=1e-7):
            return
    elif type(left) is type(right):
        if isinstance(left, dict) and left.keys() == right.keys():
            for key in left:
                equal(left[key], right[key], f"{path}.{key}")
            return
        if isinstance(left, (list, tuple)) and len(left) == len(right):
            for i, (a, b) in enumerate(zip(left, right)):
                equal(a, b, f"{path}[{i}]")
            return
        if left == right:
            return
    raise ComparisonError(f"{path}: Rust/expected {repr(left)[:180]} != BLOOD/actual {repr(right)[:180]}")


def plans(db):
    return db.execute("SELECT frame_id,slot,local_day,photo_id,reason FROM plans ORDER BY frame_id").fetchall()


def cases(db, repo, count):
    theme = db.execute("SELECT id FROM themes WHERE name='Liftoff'").fetchone()
    require(theme is not None, "no Liftoff theme after migration")
    members = (repo / "src/catalog/members.sql").read_text()
    # Stable valid regions, one per source so misses cover distinct decodes.
    regions = db.execute(members + """
        SELECT min(id) FROM members WHERE w>0 AND h>0 AND x>=0 AND y>=0 AND x+w<=1 AND y+h<=1
          AND recognizable AND NOT excluded GROUP BY photo_id ORDER BY photo_id LIMIT ?
        """, (count + 1,)).fetchall()
    require(len(regions) == count + 1, "not enough eligible portraits for distinct cache misses")
    paths = ["/api/portrait/" + quote(rid, safe="") for rid, in regions]
    return theme[0], paths[0], paths[1:]


def workload(server, db, theme, hit, miss):
    yield "state.cached", server.get("/api/state"), json_body
    yield "photos.page2", server.get("/api/photos?offset=48"), json_body
    yield "subjects", server.get("/api/subjects"), json_body
    yield "theme.liftoff", server.get(f"/api/themes/{theme}"), json_body
    yield "portrait.hit", server.get(hit), portrait_body
    yield "portrait.miss", server.get(miss), portrait_body
    with db:
        db.execute("DELETE FROM plans")
    yield "state.uncached", server.get("/api/state"), json_body


def portrait_body(response):
    return jpeg_body(response, portrait=True)


def instant(text):
    value = datetime.fromisoformat(text)
    require(value.tzinfo is not None and not value.microsecond,
            "frame timestamps must include an offset and use whole seconds")
    return int(value.timestamp())


def delivery(server, db, state):
    frame = next((f for f in state["frames"] if f["preview"]["photo_id"] is not None), None)
    require(frame is not None, "no planned photo for simulated delivery")
    pull_id = "nasa-comparison-pull"
    params = urlencode(dict(device_id="nasa-comparison-canvas", pull_id=pull_id,
                            cron_time=frame["next_wake"], battery=75))
    token = "nasa-comparison-" + frame["id"]
    path = f"/eink_pull?{params}"
    offer = json_body(server.get(path, token=token))
    require(offer["status"] == 200 and offer["type"] == "SHOW", "pull must offer a photo")
    url = urlsplit(offer["data"]["image_url"])
    require(url.scheme == "http" and url.netloc == f"{HOST}:{server.port}" and not url.query and
            not url.fragment and re.fullmatch(r"/eink_images/[0-9a-fA-F]{32}_[PL]\.jpg", url.path),
            "pull did not offer a private URL on the child origin")
    require(url.path.endswith("_L.jpg" if frame["orientation"] == "landscape" else "_P.jpg"),
            "offer filename does not match the frame orientation")
    next_wake = instant(offer["data"]["next_cron_time"])
    require(next_wake > time.time(), "next wake from pull is not in the future")
    equal(offer, json_body(server.get(path, token=token)), "retry returns the same offer")
    info = jpeg_body(server.get(url.path))
    equal(tuple(sorted((frame["width"], frame["height"]))), info, "frame JPEG geometry")

    def receipt():
        return db.execute("""SELECT d.photo_id,d.crop,d.confirmed,d.filename,d.slot,d.next_wake,
                                    f.battery,f.device_id FROM receipts r
            JOIN deliveries d ON (d.frame_id,d.slot)=(r.frame_id,r.slot)
            JOIN frames f ON r.frame_id=f.id WHERE r.frame_id=? AND r.pull_id=?""",
                          (frame["id"], pull_id)).fetchall()

    saved = receipt()
    require(len(saved) == 1, "pull must persist exactly one receipt")
    photo, crop, confirmed, filename, slot, wake, battery, device = saved[0]
    equal((frame["preview"]["photo_id"], frame["preview"]["crop"], None, url.path.rsplit("/", 1)[1],
           instant(frame["next_wake"]), next_wake, 75, "nasa-comparison-canvas"),
          (photo, json.loads(crop), confirmed, filename, instant(slot), instant(wake), battery, device),
          "offer receipt")
    ack = json_body(server.get(f"/eink_signal?pull_id={pull_id}&success=1", token=token))
    updated = receipt()
    require(ack["status"] == 200 and len(updated) == 1 and updated[0][2] == 1,
            "signal did not confirm delivery")
    offer["data"]["image_url"] = "<loopback>/eink_images/<offer>" + url.path[-6:]
    offer["data"]["next_cron_time"] = next_wake
    return offer, ack, info, photo, json.loads(crop)


def parity(server, db, theme, hit, misses):
    json_body(server.get("/api/state"))
    portrait_body(server.get(hit))
    cached = plans(db)
    require(len(cached) == len(FRAMES), "state did not populate plans")
    expected = {}
    for name, response, decode in workload(server, db, theme, hit, misses[0]):
        expected[name] = decode(response)
        if name == "state.cached":
            equal(cached, plans(db), "cached plans unchanged")
    rebuilt = plans(db)
    require(len(rebuilt) == len(FRAMES), "uncached state did not rebuild plans")
    state = expected["state.uncached"]
    require(state["photo_total"] == 108 and state["analysis_pending"] == 0 and state["names"] and
            len(expected["photos.page2"]["photos"]) == 48 and expected["subjects"] and
            expected["theme.liftoff"]["confirmed"], "fixture responses are not representative")
    expected["plans"] = rebuilt
    expected["photo-ids"] = json_body(server.get("/api/photo-ids"))
    require(len(expected["photo-ids"]) == 108, "incomplete photo index")
    expected["photos"] = [json_body(server.get(f"/api/photos/{pid}")) for pid in expected["photo-ids"]]
    expected["groups"] = [json_body(server.get("/api/subjects/" + quote(group["cover"]["id"], safe="")))
                          for group in expected["subjects"]]
    for path in ("unnamed-subjects", "subject-matches"):
        expected[path] = json_body(server.get("/api/" + path))
    expected["themes"] = [json_body(server.get(f"/api/themes/{item['id']}")) for item in state["themes"]]
    expected["portrait.second-miss"] = portrait_body(server.get(misses[1]))
    expected["portrait.not-found"] = json_body(server.get("/api/portrait/nasa-benchmark-absent", status=404))
    expected["delivery"] = delivery(server, db, state)
    return expected


def timed(server, db, theme, hit, misses, expected):
    json_body(server.get("/api/state"))
    portrait_body(server.get(hit))
    samples = {}
    for i, miss in enumerate(misses):
        for name, response, decode in workload(server, db, theme, hit, miss):
            value = decode(response)  # validation and parsing are outside the latency timer
            if name in ("state.cached", "state.uncached"):
                require(value["today"] == expected[name]["today"],
                        "fixture day changed during comparison; rerun away from midnight")
            if i >= WARMUP:
                samples.setdefault(name, []).append(response[0])
    return samples


def report(samples, resources):
    def summary(trials):
        medians = [median(trial) for trial in trials]
        ordered = sorted(ms for trial in trials for ms in trial)
        p95 = ordered[math.ceil(0.95 * len(ordered)) - 1]
        return f"{mean(medians):8.3f} / {p95:8.3f}   [" + ", ".join(f"{m:.3f}" for m in medians) + "]"

    print("\nLatency in ms: average trial median / pooled p95   [individual trial medians]")
    for name in samples["Rust"]:
        for label in samples:
            print(f"{name:20} {label:5} {summary(samples[label][name])}")
    print("\nServe lifetime (including startup and warmup, excluding migration and parity)")
    for label, trials in resources.items():
        for trial, (cpu, initial, final, peak) in enumerate(trials, 1):
            print(f"{label:5} round {trial}: CPU {cpu:.3f} s, RSS at readiness {initial:.1f} MiB, "
                  f"after workload {final:.1f} MiB, peak {peak:.1f} MiB")
        cpu, initial, final, peak = map(mean, zip(*trials))
        print(f"{label:5} average: CPU {cpu:.3f} s, RSS {initial:.1f} / {final:.1f} / {peak:.1f} MiB")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    for name in ("rust", "blood", "fixture", "repo", "scratch"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--check-only", action="store_true", help="skip timing after parity")
    parser.add_argument("--rounds", type=int, default=3, choices=range(2, 7), help="alternating pairs (default: 3)")
    parser.add_argument("--iterations", type=int, default=16, metavar="N", help="samples per endpoint per run (5–24, default: 16)")
    args = parser.parse_args()
    require(platform.system() == "Darwin" and Path(LSOF).is_file(), "requires macOS with native lsof")
    require(5 <= args.iterations <= 24, "iterations must be between 5 and 24")
    fixture, repo = folder(args.fixture), folder(args.repo)
    scratch = args.scratch.resolve()
    require(not scratch.is_relative_to(fixture) and not scratch.is_relative_to(repo),
            "scratch must be outside the fixture and repository")
    scratch.mkdir(mode=0o700, exist_ok=True)
    scratch = folder(scratch)
    builds = [("Rust", args.rust.resolve(strict=True)), ("BLOOD", args.blood.resolve(strict=True))]
    require(all(binary.is_file() and os.access(binary, os.X_OK) for _, binary in builds), "expected local executables")
    require(not builds[0][1].samefile(builds[1][1]), "provide two different executables")
    with tempfile.TemporaryDirectory(prefix="stillroom-compare-", dir=scratch) as root:
        root = Path(root)
        seed, ids = prepare_fixture(fixture, repo, root)
        count = 2 if args.check_only else args.iterations + WARMUP

        def run(binary, expected=None, expected_targets=None):
            with private_copy(root, seed, ids, repo) as (home, db_path):
                with serving(binary, home, db_path) as server, sqlite(db_path, "rw") as db:
                    targets = cases(db, repo, count)
                    if expected is None:
                        result = parity(server, db, *targets)
                        accounting = None
                    else:
                        equal(expected_targets, targets, "timing targets")
                        initial = server.rss_mib()
                        result = timed(server, db, *targets, expected)
                        accounting = (initial, server.rss_mib())
                return result, targets, (server.usage, accounting)

        rust, targets, _ = run(builds[0][1])
        blood, blood_targets, _ = run(builds[1][1])
        equal(targets, blood_targets, "parity targets")
        equal(rust, blood, "parity")
        print("NASA fixture and functional parity passed.", flush=True)
        if args.check_only:
            return
        print(f"{args.rounds * args.iterations} samples per endpoint per build; "
              f"{WARMUP} warmup passes per run.", flush=True)
        samples = {label: {} for label, _ in builds}
        resources = {label: [] for label, _ in builds}
        for round_ in range(args.rounds):
            for label, binary in (builds if round_ % 2 == 0 else reversed(builds)):
                values, _, (usage, rss) = run(binary, rust, targets)
                resources[label].append((usage.ru_utime + usage.ru_stime, *rss, usage.ru_maxrss / 2**20))
                for name, times in values.items():
                    samples[label].setdefault(name, []).append(times)
        report(samples, resources)


if __name__ == "__main__":
    try:
        main()
    except (ComparisonError, OSError, sqlite3.Error, ValueError, subprocess.SubprocessError) as error:
        sys.exit(f"Comparison aborted: {error}")
