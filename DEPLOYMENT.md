# Operating Stillroom

The [quick start](README.md#quick-start) runs three Compose services from one image:

- `web` serves the dashboard and frames on HTTP port `13536`, using host networking for mDNS.
- `worker` analyzes photos offline at startup and after uploads or edits.
- `migrate` updates the database, then exits. Code `0` means success.

## Internal HTTPS deployment

Use one `APP_URL` without a path, e.g. `https://stillroom.example.com`. From the frames’ network, verify DNS and the full certificate chain from a public CA.

Forward to `http://<docker-host>:13536` without redirects. Preserve paths, `Host` and `X-Access-Token`. Restrict port `13536` to the proxy and loopback.

**Enforce access at the proxy.** Stillroom sees the proxy’s address and has no login.

| Connection | Allow |
| --- | --- |
| Trusted browsers → proxy | Dashboard and `/api/*`, including 256 MiB uploads to `/api/photos`. |
| Separate device network → proxy | Only the frames’ reserved addresses, and only `GET` on `/eink_pull`, `/eink_signal` and `/eink_images/*`. |
| Server → awake frame | TCP `80` for registration, **Sync now** and **Show now**. |

[Canvas image responses](https://github.com/ARPOBOT-BLOOMIN8/eink_canvas_home_assistant_component/blob/main/docs/Schedule_Pull_API.md#54-static-file-http-server-requirements) must return `200`, `Content-Type: image/jpeg` and an accurate `Content-Length`, without compression or chunked transfer.

## Updates

[Back up](#back-up-and-restore) first. For [older installations](#upgrading-older-installations), check the migration notes below. Update between wakes in the same Compose project to reuse the volume.

```sh
docker compose pull
docker compose up -d
docker compose ps -a
```

Compose tracks `latest`. To pin a version, use the **top-level digest** from `docker buildx imagetools inspect ghcr.io/goncalossilva/stillroom:latest` in the shared `image` field:

```yaml
image: ghcr.io/goncalossilva/stillroom@sha256:<index-digest>
```

### Upgrading older installations

- **Photo mounts:** Switch to the [current Compose file](compose.yaml), keep `APP_URL` and remove old library settings. Cached photos carry over. Re-upload the original to repair a missing copy.
- **Proxy filters:** Replace `/images/*` with `/eink_images/*`. Frames with old URLs must pull again.
- **Labels:** Older upgrades clear labels on [background people](worker/README.md#what-the-models-do).
- **Cats:** The worker reruns the current cat detector once on photos with automatic cat boxes. Drawings and unchanged boxes keep their reviews. **Replaced or removed boxes lose their names and reviews.** Check **Subjects** after indexing. Excluded photos wait until included again.
- **People:** [Back up](#back-up-and-restore) before upgrading. The worker [redetects people](docs/photo-analysis.md#what-the-boxes-mean) once on existing photos. **It removes body-only labels and any old face or drawn person box without a clear match.** Clear matches keep their names and reviews on the new boxes. If this refresh already ran, the worker checks once for missed faces at the new detection threshold. An unreviewed body box is removed when it contains the center of a detected foreground face. Existing face boxes, drawings and reviews stay in place. Excluded photos wait until included again.
- **Faces inside cats:** The upgrade rechecks automatic faces fully inside detected cats, even if an earlier check finished. Drawings, labels, rejected names and manual groups stay protected. A **Keep separate** decision alone doesn’t confirm a person. Removing such a face requires agreement at two resolutions and an independent cat-head detection at the same spot. Separations between surviving appearances stay in place. No manual reindex is needed.

## Troubleshooting

- **Startup or indexing fails:** Run `docker compose logs web worker migrate`. In an x86-64 VM, check the guest for AVX2, AES and PCLMULQDQ.
- **Discovery fails:** Wake the frame and choose **Add by IP**. Multicast may not cross VLANs.
- **Frame IP changed:** Use **Edit frame**, even while it sleeps. This preserves its token and schedule.
- **`APP_URL` changed:** Recreate `web` and re-register each awake frame. A backend-only address change doesn’t require this.

## Back up and restore

The `/data` volume holds the catalog, frame tokens, reviews, history and resized photos. Keep backups private and **back up originals separately**. `docker compose down -v` deletes the volume.

### Back up

Stop the stack for a consistent SQLite backup. Save `compose.yaml`, `.env` and the image digest alongside the archive.

```sh
umask 077
backup="stillroom-$(date -u +%Y%m%dT%H%M%SZ).tgz"
docker compose stop &&
  docker compose run --rm --no-deps -T --entrypoint tar migrate -C /data -czf - . > "$backup.tmp" &&
  mv "$backup.tmp" "$backup"
docker compose up -d
```

### Restore

Stop the old stack to free its port. Use the matching image and `.env`, set `backup` to the archive path and restore into a fresh volume:

```sh
docker compose -p stillroom-restore run --rm --no-deps -T --entrypoint sh migrate -ec '
  test -z "$(ls -A /data)" || { echo "Restore target is not empty" >&2; exit 1; }
  tar -xzf - -C /data
' < "$backup" && docker compose -p stillroom-restore up -d
```

Keep using `-p stillroom-restore`. Verify frames, calendar and names before retiring the old volume.

## Build from source

Configure `.env` as in the quick start. Set the shared `image` in `compose.yaml` to `stillroom:local`. The build downloads and verifies about 660 MB of [model weights](worker/licenses/NOTICE.md).

```sh
docker build -t stillroom:local .
docker compose up -d --pull never
```

### Checks

Run the same targets as CI:

```sh
docker build --target dashboard-check .
docker build --target blood-check .
docker build --target python-check .
```

For this experiment, use Node 26, Python 3.14, [Blood 0.0.19](https://github.com/anomalyco/blood/releases/tag/v0.0.19), Clang 16+ and SQLite with development headers. Run from a checkout without `.env` so the tests can’t load private settings.

```sh
npm ci --ignore-scripts --no-audit --no-fund
blood pkg fetch

# Offline from here
npm run check
python3 src/resources.py
blood check
blood lint src/*.blood
blood test --release --frozen
blood build --release --frozen -o ./stillroom
python3 tests/backend.py
```

Run `./stillroom` from the repository root. It reads `static/` and `dist/*.js` at runtime. After dashboard edits, run `npm run build` or `npm run check`. After SQL edits, rerun `python3 src/resources.py` and rebuild the backend.

[Worker checks](worker/README.md#development-checks) · [Frame simulator](tests/frame_simulator/README.md)
