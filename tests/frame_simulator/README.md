# Awake Canvas integration test

Run from the repository root using a local Docker Engine and the **runtime** app image with its bundled models:

```sh
docker build -t stillroom:local .
bash tests/frame_simulator/run.sh
```

The harness uses `APP_URL=http://sim-web:13536` on a disposable internal network and indexes the bundled `astronaut.jpg` fixture with an offline worker. It uses a fresh SQLite volume, publishes no ports, and does not use your Compose project, photo library, or frames. It neither pulls an image nor downloads models.

The simulator opens the dashboard and reads its catalog without signing in. It checks that a cross-origin registration is rejected, registers an awake Canvas with `Origin` matching `APP_URL`, and waits for the scheduled pull (about one minute). Pulls and acknowledgments require the provisioned device token. The simulator checks that the image is served directly with the right headers, baseline JPEG dimensions, and landscape wire rotation. A retry with a new UUID must confirm exactly one delivery. The queued scan must also store an embedding for the fixture.

This does not test real device discovery, firmware decoding, wake reliability, or battery use.
