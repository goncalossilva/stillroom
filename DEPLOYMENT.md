# Operating Stillroom

Start with the [quick start](README.md#quick-start). The same image runs a one-shot migration, the web server and an offline indexing worker. The web server uses Linux host networking for mDNS and listens on HTTP port `13536`. If multicast doesn’t cross your VLAN, register the awake frame by IP.

## Internal HTTPS deployment

Use one origin for the dashboard, frame callbacks and image URLs. To use `APP_URL=https://stillroom.example.com`:

1. Point your own hostname at the internal proxy. From the frames’ network, verify DNS and the **full certificate chain from a public CA**.
2. Forward requests to `http://<docker-host>:13536` and preserve the original `Host` header. Restrict the backend port to the proxy and loopback. Restrict the proxy route to trusted clients too: Stillroom sees the proxy as its peer and has no login.
3. Pass `/eink_pull`, `/eink_signal` and `/images/` through without redirects. Forward `X-Access-Token` on frame requests. The [Canvas protocol](https://github.com/ARPOBOT-BLOOMIN8/eink_canvas_home_assistant_component/blob/main/docs/Schedule_Pull_API.md#54-static-file-http-server-requirements) requires a direct `200` for images, `Content-Type: image/jpeg`, accurate `Content-Length`, no compression and no chunked transfer.

Each frame receives its own token at registration. If `APP_URL` changes, recreate the web container and re-register each frame while it’s awake. Changing only the proxy’s backend address doesn’t require re-registration.

## Photo storage

Only the worker mounts originals, at `/photos`. Its default UID `10001` needs read access to files and traversal access to directories. Mount network shares before starting the stack. Docker won’t create a missing source directory.

For a NAS or portable library, put a unique identifier in `.stillroom-library-id` at the photo root and set `LIBRARY_MARKER` in `.env` to the same value. Keep the file with the originals. Without a marker, Stillroom checks the directory’s device number and inode. The device number can change after a reboot, especially on ZFS.

To add a marker to an existing unmarked library, first confirm the original storage is mounted. Create the marker, set `LIBRARY_MARKER` and run `docker compose up -d`. The worker verifies every indexed path against its saved SHA-256 before accepting the marker. Restore any missing, renamed or changed originals first. Once accepted, the marker is required on every scan and cannot be replaced by changing the setting.

The local `data` volume holds the SQLite catalog, frame tokens, reviews, delivery history, embeddings and generated JPEGs. Treat it and its backups as private. Back up originals separately.

## Updates and troubleshooting

The supplied Compose file pulls `ghcr.io/goncalossilva/stillroom:latest` for `linux/amd64` or `linux/arm64`. To control upgrades, pin the shared `image` to `:latest@sha256:<index-digest>` using the top-level digest from `docker buildx imagetools inspect ghcr.io/goncalossilva/stillroom:latest`.

Back up before updating. Keep the same Compose project to reuse the data volume, then run:

```sh
docker compose pull
docker compose up -d
docker compose ps -a
```

`migrate` exiting **0** is normal. Use `docker compose logs web worker migrate` to diagnose startup or indexing. Scans run at startup and every 15 minutes. **Scan library** requests one sooner.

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

Restore with the matching image, `.env` and photo mount into a fresh volume. Stop the old stack before starting the restored one on the same host port.

```sh
docker compose -p stillroom-restore run --rm --no-deps -T --entrypoint sh migrate -ec '
  test -z "$(ls -A /data)" || { echo "Restore target is not empty" >&2; exit 1; }
  tar -xzf - -C /data
' < "$backup" && docker compose -p stillroom-restore up -d
```

Check the frames, calendar and reviewed names before retiring the old volume. Keep using the restored project name.

## Build from source

From a checkout, configure the mount and `.env` as in the quick start. The build downloads and verifies about 552 MB of [model weights](worker/licenses/NOTICE.md). To use your build without pulling from GHCR, change the shared `image` in `compose.yaml` to `stillroom:local`, then run:

```sh
docker build -t stillroom:local .
docker compose up -d --pull never
```

Run the same offline checks as CI with `docker build --target rust-check .` and `docker build --target python-check .`. The [frame simulator](tests/frame_simulator/README.md) exercises registration, delivery and acknowledgement without hardware.
