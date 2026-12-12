#!/usr/bin/env bash
set -euo pipefail

if (( $# > 1 )); then
    echo 'Usage: bash tests/frame_simulator/run.sh [LOCAL_APP_IMAGE]' >&2
    exit 2
fi
image=${1:-stillroom:local}
origin=http://sim-web:13536
fixture=$(cd -- "$(dirname -- "$0")" && pwd)
photo=$fixture/../../worker/tests/fixtures/astronaut.jpg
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

# No published ports, external networks, real libraries, or pulls.
docker network create --internal "$name" >/dev/null
runtime=(--pull=never --init --read-only --cap-drop=ALL --security-opt=no-new-privileges
         --tmpfs /tmp:'rw,noexec,nosuid,nodev,size=64m,mode=1777')
app=("${runtime[@]}" --mount "type=volume,source=$name-data,target=/data")
photo_mount=(--mount "type=bind,source=$photo,target=/photos/astronaut.jpg,readonly")

docker run --rm --network none "${app[@]}" "$image" migrate --force
docker run -d --name "$name-web" --network "$name" --network-alias sim-web \
    "${app[@]}" -e "APP_URL=$origin" \
    "$image" >/dev/null
docker run -d --name "$name-worker" --network none "${app[@]}" "${photo_mount[@]}" \
    --cpus=2.0 --memory=4g "$image" queue:work --max-jobs=1 >/dev/null

docker run --rm --name "$name-frame" --network "$name" "${runtime[@]}" \
    --sysctl net.ipv4.ip_unprivileged_port_start=80 \
    -e "APP_URL=$origin" "${photo_mount[@]}" \
    --mount "type=bind,source=$fixture,target=/sim,readonly" \
    --entrypoint python "$image" /sim/awake.py

# The dashboard can see the normalized photo before inference completes. Also require the
# real model pass to finish successfully instead of treating reconciliation alone as indexing.
for ((i = 0; i < 30; i++)); do
    worker_state=$(docker inspect --format '{{.State.Status}} {{.State.ExitCode}}' "$name-worker")
    [[ $worker_state == exited* ]] && break
    sleep 1
done
if [[ $worker_state != 'exited 0' ]]; then
    echo "The one-job worker did not finish successfully: $worker_state" >&2
    exit 1
fi
docker exec -i "$name-web" python - <<'PY'
import sqlite3

with sqlite3.connect("file:/data/stillroom.sqlite3?mode=ro", uri=True) as db:
    assert db.execute("SELECT 1 FROM photos WHERE length(embedding) > 0").fetchone(), "missing embedding"
print("The queued scan stored an embedding for astronaut.jpg")
PY
