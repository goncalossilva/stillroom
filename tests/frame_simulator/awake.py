"""An awake Canvas and dashboard client on the same isolated Docker network."""

import ipaddress
import json
import os
import socket
import time
from datetime import UTC, datetime
from hashlib import sha256
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from io import BytesIO
from pathlib import Path
from threading import Thread
from urllib.parse import quote, urlencode, urlsplit
from uuid import uuid4

from PIL import Image, ImageChops, ImageOps, ImageStat

ORIGIN = os.environ["APP_URL"]
WEB = urlsplit(ORIGIN)
SERIAL = "TEST-CANVAS-SERIAL"
WIDTH, HEIGHT = 480, 800
PHOTO = Path("/fixture/astronaut.jpg")


class Canvas(BaseHTTPRequestHandler):
    info_requests = 0
    settings = None

    def reply(self, body):
        data = json.dumps(body).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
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
                "battery": 84,
                "width": HEIGHT,
                "height": WIDTH,
                "screen_model": "EL073TF1",
            }
        )

    def do_PUT(self):
        if self.path != "/upstream/pull_settings":
            return self.send_error(404)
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


def check_rendition(url):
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
    with Image.open(BytesIO(data)) as encoded, Image.open(PHOTO) as original:
        assert encoded.size == (WIDTH, HEIGHT) and encoded.mode == "RGB"
        # Undo the wire rotation as the frame would. Compare against the actual source's
        # landscape projection, allowing JPEG/resampling error but not a reversed rotation.
        displayed = encoded.transpose(Image.Transpose.ROTATE_90)
        expected = ImageOps.pad(
            ImageOps.exif_transpose(original).convert("RGB"),
            (HEIGHT, WIDTH),
            color="white",
        )
        diff = ImageChops.difference(displayed.resize((32, 32)), expected.resize((32, 32)))
        mean = ImageStat.Stat(diff).mean
        assert max(mean) < 4, mean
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
    check_rendition(first["data"]["image_url"])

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
    (delivery,) = frame["history"]
    assert delivery["confirmed"] is True and delivery["photo_id"] == photo_id, delivery
    print(
        "Same slot with a new UUID returned the same JPEG URL and wake time; "
        "ack via retry UUID confirmed exactly one dashboard delivery"
    )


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
