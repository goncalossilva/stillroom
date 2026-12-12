# Awake Canvas integration test

Run from the repository root using a local Docker Engine and the **runtime** app image with its bundled models:

```sh
docker build -t stillroom:local .
bash tests/frame_simulator/run.sh
```

The harness uses `APP_URL=http://sim-web:13536` on a disposable internal network. It uses a fresh `/data` volume, publishes no ports, and does not use your Compose project, photo library, or frames. It neither pulls an image nor downloads models.

The simulator opens the dashboard without signing in, uploads the bundled `astronaut.jpg` fixture through `POST /api/photos`, and checks that it appears in the catalog. It checks that a cross-origin registration is rejected, registers an awake Canvas with `Origin` matching `APP_URL`, and waits for the scheduled pull (about one minute). Pulls and acknowledgments require the provisioned device token. The simulator checks that the image is served directly with the right headers, baseline JPEG dimensions, and landscape wire rotation. A retry with a new UUID must confirm exactly one delivery. The offline worker must also store an embedding for the uploaded photo.

This does not test real device discovery, firmware decoding, wake reliability, or battery use.
