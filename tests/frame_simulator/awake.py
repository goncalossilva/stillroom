"""An awake Canvas and dashboard client on the same isolated Docker network."""

import ipaddress
import json
import os
import socket
import time
from datetime import UTC, datetime
from email import policy
from email.parser import BytesParser
from hashlib import sha256
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from io import BytesIO
from pathlib import Path
from threading import Thread
from urllib.parse import quote, urlencode, urlsplit
from uuid import uuid4

from PIL import Image, ImageChops, ImageStat

ORIGIN = os.environ["APP_URL"]
WEB = urlsplit(ORIGIN)
SERIAL = "TEST-CANVAS-SERIAL"
WIDTH, HEIGHT = 480, 800
PHOTO = Path("/fixture/astronaut.jpg")


class Canvas(BaseHTTPRequestHandler):
    info_requests = 0
    snapshots = 0
    settings = None
    reject_settings = False
    upload = None

    def reply(self, body):
        data = json.dumps(body).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if self.path == "/gallerys/default/start_P.jpg":
            Canvas.snapshots += 1
            data = PHOTO.read_bytes()
            self.send_response(200)
            self.send_header("Content-Type", "image/jpeg")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
            return
        if self.path != "/deviceInfo":
            return self.send_error(404)
        Canvas.info_requests += 1
        self.reply(
            {
                "sn": SERIAL,
                "name": "Test Canvas",
                "ms_code": "ARPO",
                "type": "warptrek",
                "bt_mac": "020000000001",
                "battery": 16,
                "version": "1.2.3",
                "image": "/gallerys/default/start_P.jpg",
                "width": HEIGHT,
                "height": WIDTH,
                "screen_model": "EL073TF1",
            }
        )

    def do_POST(self):
        assert self.path == "/upload?show_now=1&gallery=default&filename=stillroom_L.jpg"
        assert "Transfer-Encoding" not in self.headers
        headers = f'Content-Type: {self.headers["Content-Type"]}\r\n\r\n'.encode()
        body = self.rfile.read(int(self.headers["Content-Length"]))
        message = BytesParser(policy=policy.default).parsebytes(headers + body)
        (part,) = message.iter_parts()
        assert part.get_param("name", header="Content-Disposition") == "image"
        assert part.get_filename() == "stillroom_L.jpg" and part.get_content_type() == "image/jpeg"
        Canvas.upload = part.get_payload(decode=True)
        self.reply({"status": 100, "path": "/gallerys/default/"})

    def do_PUT(self):
        if self.path != "/upstream/pull_settings":
            return self.send_error(404)
        if Canvas.reject_settings:
            return self.reply({"upstream_on": False})
        Canvas.settings = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.reply({"upstream_on": Canvas.settings["upstream_on"]})


def request(path, *, body=None, headers=None, status=200):
    # HTTPConnection does not use proxies, follow redirects or decompress the response.
    connection = HTTPConnection(WEB.hostname, WEB.port, timeout=10)
    headers = dict(headers or {})
    try:
        if body is None:
            connection.request("GET", path, headers=headers)
        elif isinstance(body, bytes):
            connection.request("POST", path, body, headers)
        else:
            headers["Content-Type"] = "application/json"
            connection.request("POST", path, json.dumps(body), headers)
        response = connection.getresponse()
        data = response.read()
        assert response.status == status, (path, response.status, data[:256])
        return response.headers, data
    finally:
        connection.close()


def wait_for(predicate, seconds, message):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        result = predicate()
        if result:
            return result
        time.sleep(0.5)
    raise AssertionError(message)


def ready():
    try:
        return request("/up")
    except OSError:
        return False


def jpeg_sof(data):
    assert data[:2] == b"\xff\xd8" and data[-2:] == b"\xff\xd9", "missing JPEG markers"
    offset = 2
    while offset < len(data):
        marker, kind = data[offset : offset + 2]
        assert marker == 0xFF, "invalid JPEG marker"
        offset += 2
        if 0xC0 <= kind <= 0xCF and kind not in (0xC4, 0xC8, 0xCC):
            return kind
        if kind == 0xDA:
            break
        size = int.from_bytes(data[offset : offset + 2], "big")
        assert size >= 2, "invalid JPEG segment"
        offset += size
    raise AssertionError("missing JPEG Start of Frame")


def check_rendition(url, crop, preview):
    parsed = urlsplit(url)
    assert f"{parsed.scheme}://{parsed.netloc}" == ORIGIN, url
    assert parsed.path.startswith("/eink_images/") and parsed.path.endswith("_L.jpg"), url
    assert not parsed.query and not parsed.fragment, url
    headers, data = request(parsed.path)
    assert headers.get_all("Content-Type") == ["image/jpeg"], headers
    assert headers.get_all("Content-Length") == [str(len(data))], headers
    for header in ("Transfer-Encoding", "Content-Encoding", "Location"):
        assert header not in headers, headers
    assert jpeg_sof(data) == 0xC0, "expected baseline Start of Frame (SOF0)"
    with Image.open(BytesIO(data)) as encoded, Image.open(BytesIO(preview)) as source:
        assert encoded.size == (WIDTH, HEIGHT) and encoded.mode == "RGB"
        # Undo the wire rotation as the frame would. Compare against the dashboard's
        # enhanced landscape projection, allowing JPEG/resampling error.
        displayed = encoded.transpose(Image.Transpose.ROTATE_90)
        x, y, w, h = (crop[k] for k in ("x", "y", "w", "h"))
        assert abs(w * source.width / (h * source.height) - HEIGHT / WIDTH) < 0.001
        expected = source.crop(
            (x * source.width, y * source.height, (x + w) * source.width, (y + h) * source.height)
        ).resize((HEIGHT, WIDTH))
        diff = ImageChops.difference(displayed.resize((32, 32)), expected.resize((32, 32)))
        mean = ImageStat.Stat(diff).mean
        assert max(mean) < 4, mean
    assert data == Canvas.upload, "Preview, Show now and the scheduled pull must use the same crop"
    print(
        f"GET {parsed.path}: direct HTTP 200; Content-Type: image/jpeg; "
        f"Content-Length: {len(data)}; no transfer/content encoding; "
        f"SOF0 RGB {WIDTH}x{HEIGHT}, clockwise landscape wire rotation confirmed"
    )


def run_flow(ip):
    wait_for(ready, 30, "web did not start")
    request("/")

    def state():
        return json.loads(request("/api/state")[1])

    original = PHOTO.read_bytes()
    photo_id = sha256(original).hexdigest()
    _, uploaded = request(
        "/api/photos",
        body=original,
        headers={
            "Origin": ORIGIN,
            "Content-Type": "application/octet-stream",
            "X-Photo-Name": quote(PHOTO.name, safe=""),
        },
    )
    assert json.loads(uploaded) == {"status": "added", "id": photo_id}, uploaded
    (photo,) = state()["photos"]
    assert photo["id"] == photo_id, photo
    print(f"Dashboard catalog includes uploaded {PHOTO.name}")

    action = {
        "op": "frame_add",
        "host": ip,
        "name": "Offline simulator",
        "orientation": "landscape",
    }
    request("/api/action", body=action, headers={"Origin": "http://other.invalid"}, status=403)
    assert Canvas.info_requests == 0, "cross-origin POST reached the frame"
    _, body = request("/api/action", body=action, headers={"Origin": ORIGIN})
    assert json.loads(body) == {"ok": True, "id": SERIAL}, body
    assert Canvas.info_requests == 2, Canvas.info_requests
    settings = Canvas.settings
    assert settings is not None and settings["upstream_on"] is True
    assert settings["upstream_url"] == ORIGIN
    assert settings["token"]
    slot = settings["cron_time"]
    cron = datetime.fromisoformat(slot)
    assert slot.endswith("Z") and cron > datetime.now(UTC), slot
    print(f"Dashboard verified simulated frame at {ip}:80 twice and armed {slot}")
    snapshot = f"/api/frames/{SERIAL}/snapshot"
    (frame,) = state()["frames"]
    assert frame["battery"] == 16 and frame["version"] == "1.2.3" and frame["snapshot"]
    headers, data = request(snapshot)
    assert headers["Content-Type"] == "image/jpeg" and jpeg_sof(data) == 0xC0
    request("/api/action", body={"op": "frame_sync", "id": SERIAL}, headers={"Origin": ORIGIN})
    assert Canvas.snapshots == 1 and Canvas.settings == settings
    wait_for(lambda: state()["photos"][0]["analyzed"], 100, "worker did not finish")
    (frame,) = state()["frames"]
    assert not frame["smart_enhance"]
    crop = frame["preview"]["crop"]
    update = {
        "op": "frame_update",
        "id": SERIAL,
        "name": frame["name"],
        "orientation": "landscape",
        "smart_enhance": True,
    }
    probes = Canvas.info_requests
    request("/api/action", body=update, headers={"Origin": ORIGIN})
    assert Canvas.info_requests == probes and Canvas.settings == settings
    thumb = f"/api/thumb/{photo_id}"
    _, plain = request(thumb)
    _, preview = request(f"{thumb}?smart_enhance=true")
    with Image.open(BytesIO(plain)) as before, Image.open(BytesIO(preview)) as after:
        original_light = ImageStat.Stat(before.convert("L")).mean[0]
        assert ImageStat.Stat(after.convert("L")).mean[0] > original_light + 3
    assert request(thumb)[1] == plain
    show = {
        "op": "frame_show",
        "id": SERIAL,
        "photo_id": photo_id,
        "orientation": "landscape",
        "next_wake": slot,
        "crop": crop,
        "smart_enhance": True,
    }
    stale = {**show, "smart_enhance": False}
    request("/api/action", body=stale, headers={"Origin": ORIGIN}, status=409)
    stale = {**show, "crop": {**crop, "h": 0}}
    request("/api/action", body=stale, headers={"Origin": ORIGIN}, status=409)
    assert Canvas.upload is None
    request("/api/action", body=show, headers={"Origin": ORIGIN})
    (frame,) = state()["frames"]
    (upload,) = frame["history"]
    assert Canvas.upload and upload["immediate"] and upload["confirmed"] is None
    assert frame["smart_enhance"] and upload["smart_enhance"]
    assert frame["next_wake"] == slot and frame["snapshot"] and Canvas.settings == settings
    print("Initial picture synced once. Show now uploaded without confirming or changing the wake.")
    wait_for(lambda: datetime.now(UTC) >= cron, 75, "scheduled wake did not arrive")

    access = {"X-Access-Token": settings["token"]}

    def pull_path(pull_id, battery):
        query = urlencode(
            {
                "device_id": "test-canvas-pull-id",
                "pull_id": pull_id,
                "cron_time": slot,
                "battery": battery,
            }
        )
        return f"/eink_pull?{query}"

    first_path = pull_path(str(uuid4()), 84)
    request(first_path, status=401)
    first = json.loads(request(first_path, headers=access)[1])
    assert (first["status"], first["type"]) == (200, "SHOW"), first
    next_wake = first["data"]["next_cron_time"]
    assert next_wake.endswith("Z") and datetime.fromisoformat(next_wake) > cron, next_wake
    check_rendition(first["data"]["image_url"], crop, preview)

    retry_id = str(uuid4())
    retry = json.loads(request(pull_path(retry_id, 83), headers=access)[1])
    assert retry == first, (retry, first)
    query = urlencode({"pull_id": retry_id, "success": 1})
    signal_path = f"/eink_signal?{query}"
    request(signal_path, status=401)
    _, ack = request(signal_path, headers=access)
    assert json.loads(ack)["status"] == 200, ack
    (frame,) = state()["frames"]
    assert frame["id"] == SERIAL and frame["battery"] == 83 and frame["next_wake"] == next_wake
    delivery, previous = frame["history"]
    assert delivery["confirmed"] is True and delivery["photo_id"] == photo_id, delivery
    assert delivery["smart_enhance"] and previous == upload and not frame["snapshot"]
    request(snapshot, status=404)
    print(
        "Same slot with a new UUID returned the same JPEG URL and wake time; "
        "ack via retry UUID confirmed exactly one dashboard delivery"
    )

    Canvas.reject_settings = True
    request("/api/action", body=action, headers={"Origin": ORIGIN}, status=422)
    assert state()["frames"][0]["next_wake"] == next_wake
    Canvas.reject_settings = False
    request("/api/action", body=action, headers={"Origin": ORIGIN})
    assert Canvas.settings["token"] == settings["token"]
    assert state()["frames"][0]["next_wake"] == Canvas.settings["cron_time"]


if __name__ == "__main__":
    ip = socket.gethostbyname(socket.gethostname())
    assert any(
        ipaddress.ip_address(ip) in ipaddress.ip_network(block)
        for block in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16")
    ), ip
    with ThreadingHTTPServer(("0.0.0.0", 80), Canvas) as server:
        Thread(target=server.serve_forever, daemon=True).start()
        try:
            run_flow(ip)
        finally:
            server.shutdown()
