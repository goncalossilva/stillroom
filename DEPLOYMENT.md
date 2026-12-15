# Operating Stillroom

Start with the [quick start](README.md#quick-start). The same image runs a one-shot migration, the web server and an offline indexing worker. The web server uses Linux host networking for mDNS and listens on HTTP port `13536`. If multicast doesn’t cross your VLAN, register the awake frame by IP.

## Internal HTTPS deployment

Use one origin for the dashboard, frame callbacks and image URLs. To use `APP_URL=https://stillroom.example.com`:

1. Point your own hostname at the internal proxy. From the frames’ network, verify DNS and the **full certificate chain from a public CA**.
2. Forward requests to `http://<docker-host>:13536` and preserve the original `Host` header. Restrict the backend port to the proxy and loopback. Restrict the proxy route to trusted clients too: Stillroom sees the proxy as its peer and has no login.
3. If frames are on a separate network, allow their reserved addresses to reach **only** `GET /eink_*` on this host: `/eink_pull`, `/eink_signal` and `/eink_images/*`. Keep the dashboard and `/api/*` restricted to trusted clients. Preserve paths and `X-Access-Token`, without redirects. The [Canvas protocol](https://github.com/ARPOBOT-BLOOMIN8/eink_canvas_home_assistant_component/blob/main/docs/Schedule_Pull_API.md#54-static-file-http-server-requirements) requires a direct `200` for images, `Content-Type: image/jpeg`, accurate `Content-Length`, no compression and no chunked transfer.
4. Allow request bodies up to 256 MiB on `/api/photos` and enough time for the upload and image processing.

Registration, **Sync now** and **Show now** also require the server to reach the awake frame on TCP port 80. If its IP changes, use **Edit frame** to update the address, even while the frame is asleep. This doesn’t change its token or wake schedule. Stillroom checks the serial number before syncing or uploading.

Each frame receives its own token at registration. If `APP_URL` changes, recreate the web container and re-register each frame while it’s awake. Changing only the proxy’s backend address doesn’t require re-registration.

## Photo storage

The only volume is mounted at `/data`. It holds the SQLite catalog, frame tokens, reviews, delivery history, embeddings and JPEGs. For each uploaded photo, Stillroom saves a verified, normalized JPEG (longest edge at most 2560 pixels) and a thumbnail, named by the SHA-256 of the original bytes. It does not keep the original file. A frame’s initial gallery thumbnail is stored in SQLite until its first confirmed display. **Show now** uploads a JPEG to the frame’s own default gallery; deleting a photo in Stillroom does not delete copies on a device. Treat `/data` and its backups as private, and keep originals backed up separately.

The Photos page sends each file as the raw body of `POST /api/photos` with `Content-Type: application/octet-stream`. The `Origin` header must match `APP_URL`, as for other dashboard actions. The optional `X-Photo-Name` header uses `encodeURIComponent(file.name)`. A successful upload returns JSON with `status` (`added` or `duplicate`) and `id` (the SHA-256 digest); invalid images return HTTP `422`.

## Updates and troubleshooting

The supplied Compose file pulls `ghcr.io/goncalossilva/stillroom:latest` for `linux/amd64` or `linux/arm64`. To control upgrades, pin the shared `image` to `:latest@sha256:<index-digest>` using the top-level digest from `docker buildx imagetools inspect ghcr.io/goncalossilva/stillroom:latest`.

Back up before updating. Keep the same Compose project to reuse the data volume. Upgrade between wakes: the JPEG path changes from `/images/*` to `/eink_images/*`. Update any proxy path filters at the same time. A frame holding an old URL needs to repeat its pull to get the new URL. If upgrading from a version that used a photo mount, replace the old Compose file with the supplied one and remove the old library settings, keeping your `APP_URL` and updating any image pin. Active photos with cached JPEGs carry over. If a copy is missing, re-upload the same original to repair it.

The first indexing pass after upgrade automatically removes duplicate cat detections from existing photos. **A name confirmed only on a discarded box is lost, not transferred.** Check affected cats in **Subjects** after indexing, especially if their names are used in calendar rules. Hand-drawn boxes are unaffected.

To update, run:

```sh
docker compose pull
docker compose up -d
docker compose ps -a
```

`migrate` exiting **0** is normal. Use `docker compose logs web worker migrate` to diagnose startup or indexing. The worker runs at startup and after changes that need analysis, such as a new upload or a theme edit. It has no network access.

## Back up and restore

Keep your Compose file, `.env` and image digest alongside the backup. Stop the stack before archiving SQLite and its WAL. Never use `docker compose down -v` on an installation you want to keep.

```sh
umask 077
backup="stillroom-$(date -u +%Y%m%dT%H%M%SZ).tgz"
docker compose stop &&
  docker compose run --rm --no-deps -T --entrypoint tar migrate -C /data -czf - . > "$backup.tmp" &&
  mv "$backup.tmp" "$backup"
docker compose up -d
```

Restore with the matching image and `.env` into a fresh volume. Stop the old stack before starting the restored one on the same host port.

```sh
docker compose -p stillroom-restore run --rm --no-deps -T --entrypoint sh migrate -ec '
  test -z "$(ls -A /data)" || { echo "Restore target is not empty" >&2; exit 1; }
  tar -xzf - -C /data
' < "$backup" && docker compose -p stillroom-restore up -d
```

Check the frames, calendar and reviewed names before retiring the old volume. Keep using the restored project name.

## Build from source

From a checkout, configure `.env` as in the quick start. The build downloads and verifies about 660 MB of [model weights](worker/licenses/NOTICE.md). To use your build without pulling from GHCR, change the shared `image` in `compose.yaml` to `stillroom:local`, then run:

```sh
docker build -t stillroom:local .
docker compose up -d --pull never
```

From a clean checkout, Docker builds the dashboard before both Rust checks and release compilation. Only dependency downloads need network access for the checks. Run the same targets as CI:

```sh
docker build --target dashboard-check .
docker build --target rust-check .
docker build --target python-check .
```

To work without Docker, use Node 24 (including npm) and the Rust toolchain in `rust-toolchain.toml`. From the repository root:

```sh
npm ci --ignore-scripts --no-audit --no-fund
cargo fetch --locked

# Offline from here. Check builds the dashboard, lints, checks formatting and runs contract tests.
npm run check
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --frozen -- -D warnings
cargo test --workspace --all-features --frozen
cargo build --release --frozen --bin stillroom
```

After editing `dashboard/`, run `npm run build` (or `npm run check`) **before Cargo**. It replaces `dist/` rather than keeping old modules. Use `.js` paths for browser imports and register new modules in `src/web.rs`; Rust embeds them in the binary. Node isn’t needed at runtime. Use `npm run format` to format TypeScript. See [worker checks](worker/README.md#development-checks) for Python and the [frame simulator](tests/frame_simulator/README.md) for registration, delivery and acknowledgement without hardware.
