#!/usr/bin/env bash
set -euo pipefail

if (( $# > 1 )); then
    echo 'Usage: bash tests/frame_simulator/run.sh [LOCAL_APP_IMAGE]' >&2
    exit 2
fi
image=${1:-stillroom:local}
origin=http://sim-web:13536
sim=$(cd -- "$(dirname -- "$0")" && pwd)
photo=$(cd -- "$sim/../../worker/tests/fixtures" && pwd)/astronaut.jpg
docker image inspect "$image" >/dev/null

name=stillroom-frame-$(openssl rand -hex 8)
cleanup() {
    status=$?
    if [[ $status != 0 ]]; then
        docker logs "$name-web" >&2 || true
        docker logs "$name-worker" >&2 || true
    fi
    docker rm -f "$name-frame" "$name-worker" "$name-web" >/dev/null 2>&1 || true
    docker volume rm "$name-data" >/dev/null 2>&1 || true
    docker network rm "$name" >/dev/null 2>&1 || true
}
trap cleanup EXIT

# No published ports, external networks, existing volumes, or pulls.
docker network create --internal "$name" >/dev/null
runtime=(--pull=never --init --read-only --cap-drop=ALL --security-opt=no-new-privileges
         --tmpfs /tmp:'rw,noexec,nosuid,nodev,size=64m,mode=1777')
app=("${runtime[@]}" --mount "type=volume,source=$name-data,target=/data")

docker run --rm --network none "${app[@]}" "$image" migrate --force
docker run -d --name "$name-web" --network "$name" --network-alias sim-web \
    "${app[@]}" -e "APP_URL=$origin" \
    "$image" >/dev/null
docker run -d --name "$name-worker" --network none "${app[@]}" \
    --cpus=2.0 --memory=4g "$image" queue:work --concurrency=1 >/dev/null

docker run --rm --name "$name-frame" --network "$name" "${runtime[@]}" \
    --sysctl net.ipv4.ip_unprivileged_port_start=80 \
    -e "APP_URL=$origin" \
    --mount "type=bind,source=$photo,target=/fixture/astronaut.jpg,readonly" \
    --mount "type=bind,source=$sim,target=/sim,readonly" \
    --entrypoint python "$image" /sim/awake.py

# A photo can be delivered before inference completes; check that the queued job ran too.
docker exec -i "$name-worker" python - <<'PY'
import sqlite3
import time

deadline = time.monotonic() + 120
with sqlite3.connect("file:/data/stillroom.sqlite3?mode=ro", uri=True) as db:
    while time.monotonic() < deadline:
        if db.execute("SELECT 1 FROM photos WHERE length(embedding)>0").fetchone():
            print("The offline worker embedded the uploaded astronaut.jpg")
            break
        time.sleep(1)
    else:
        raise AssertionError("worker did not embed the uploaded photo")
PY
