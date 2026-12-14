# Awake Canvas integration test

Run from the repository root using a local Docker Engine and the **runtime** app image with its bundled models:

```sh
docker build -t stillroom:local .
bash tests/frame_simulator/run.sh
```

The harness uses `APP_URL=http://sim-web:13536` on a disposable internal network. It uses a fresh `/data` volume, publishes no ports, and does not use your Compose project, photo library, or frames. It neither pulls an image nor downloads models.

The simulator opens the dashboard without signing in, uploads the bundled `astronaut.jpg` fixture through `POST /api/photos`, and checks that it appears in the catalog. It checks that a cross-origin registration is rejected, registers an awake Canvas, and syncs its status and initial gallery picture. After offline analysis it enables **Smart Enhance** without contacting the device, rejects a stale preview, accepts **Show now**, then waits for the original scheduled wake (about one minute). The upload and the authenticated pull must match the enhanced preview, with the expected HTTP headers, baseline JPEG dimensions and landscape rotation. Only an authenticated display acknowledgement confirms the scheduled delivery and retires the initial thumbnail.

This does not test real device discovery, firmware decoding, wake reliability, or battery use.
