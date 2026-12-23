FROM node:26.15.1-trixie-slim@sha256:a74d637856659a6f5bb7e8e815a0c9c0be1901711ae0d0279c1e8a53e8d0c27e AS dashboard-deps
WORKDIR /app
COPY package.json package-lock.json ./
RUN npm ci --ignore-scripts --no-audit --no-fund
COPY tsconfig.json ./
COPY dashboard/ ./dashboard/

FROM dashboard-deps AS dashboard-build
RUN --network=none npm run build

FROM dashboard-deps AS dashboard-check
COPY .oxlintrc.json .oxfmtrc.json ./
RUN --network=none npm run check

# Upstream v0.0.19 SHA256SUMS.txt. Only fetch the target architecture's toolchain.
FROM scratch AS blood-amd64
ADD --checksum=sha256:1ed9c1a22f26a5de04901a0cd2ac4e5dc86fc74dc1151231d30cc01f88a1b9c8 \
    https://github.com/anomalyco/blood/releases/download/v0.0.19/blood-0.0.19-linux-x86_64.tar.gz /blood.tar.gz

FROM scratch AS blood-arm64
ADD --checksum=sha256:248d179c4d42c238a05ab8508b5de2c9ee32782290532274e8056393e46d1e90 \
    https://github.com/anomalyco/blood/releases/download/v0.0.19/blood-0.0.19-linux-arm64.tar.gz /blood.tar.gz

FROM blood-${TARGETARCH} AS blood-archive

FROM ghcr.io/astral-sh/uv:0.14.0@sha256:63f073253f2826c7776cfd6072c08003422c4ada0ed87c7edc734ad2358f2c7f AS uv

FROM python:3.14.11-slim-trixie@sha256:f184ac0582d6fbb935f7398493e0e2dc0a378afb0ee0ce9fe9cf42529e419f76 AS python-base
RUN apt-get update && \
    apt-get install -y --no-install-recommends libgomp1 && \
    rm -rf /var/lib/apt/lists/*
WORKDIR /app
ENV PATH=/opt/venv/bin:$PATH \
    PYTHONDONTWRITEBYTECODE=1 \
    PYTHONUNBUFFERED=1

FROM python-base AS blood-deps
RUN apt-get update && \
    apt-get install -y --no-install-recommends clang git libc6-dev libsqlite3-dev && \
    rm -rf /var/lib/apt/lists/*
RUN --network=none --mount=from=blood-archive,target=/release \
    mkdir /opt/blood && tar -xzf /release/blood.tar.gz -C /opt/blood
# Do not tune the shipped executable for the build runner's CPU.
ENV PATH=/opt/blood:$PATH BLOOD_CPU=generic
COPY package.blood package.lock ./
RUN sha256sum package.lock > /tmp/locked && blood pkg fetch && sha256sum -c /tmp/locked

FROM blood-deps AS blood-source
COPY src/ ./src/
COPY worker/*.sql ./worker/
RUN --network=none python src/resources.py && blood check

FROM blood-source AS blood-build
RUN --network=none blood build --release --frozen -o /usr/local/bin/stillroom

FROM blood-build AS blood-check
RUN --network=none blood lint src/*.blood && blood test --release --frozen
COPY --from=dashboard-build /app/dist/*.js /app/dist/
COPY static/ /app/static/
COPY tests/backend.py /app/tests/
RUN --network=none STILLROOM_BIN=/usr/local/bin/stillroom python /app/tests/backend.py

FROM python-base AS python-deps
COPY --from=uv /uv /usr/local/bin/uv
ENV UV_PROJECT_ENVIRONMENT=/opt/venv \
    UV_PYTHON_DOWNLOADS=never
COPY worker/pyproject.toml worker/uv.lock ./worker/
RUN uv sync --project worker --locked --no-dev --no-build

FROM python-deps AS python-check
RUN uv sync --project worker --locked --no-build
COPY worker/ ./worker/
COPY src/schema.sql src/classified_regions.sql ./src/
RUN --network=none ruff check --config worker/pyproject.toml worker && \
    ruff format --check --config worker/pyproject.toml worker && \
    ty check --project worker --python /opt/venv worker && \
    python -m unittest discover -s worker/tests -v

# Only the pinned manifest and downloader affect the model layer, not app changes.
FROM python-base AS model-download
COPY worker/models.py worker/artifacts.json ./worker/
RUN python -m worker.models

FROM python-base AS runtime
ENV APP_ENV=production \
    DATA_DIR=/data \
    SERVER_HOST=0.0.0.0 \
    SERVER_PORT=13536 \
    OMP_NUM_THREADS=2 \
    OPENBLAS_NUM_THREADS=2
RUN groupadd --system --gid 10001 stillroom && \
    useradd --system --uid 10001 --gid stillroom --home-dir /data --shell /usr/sbin/nologin stillroom && \
    install -d -m 0700 -o stillroom -g stillroom /data
COPY --link --from=model-download /models /models
COPY --from=python-deps /opt/venv /opt/venv
COPY worker/*.py worker/*.sql ./worker/
COPY LICENSE static/fonts/OFL.txt /usr/share/doc/stillroom/
COPY worker/licenses/ /usr/share/doc/stillroom/models/
COPY --from=blood-deps /opt/blood/LICENSE /opt/blood/THIRD-PARTY-NOTICES.md /opt/blood/UNICODE-LICENSE.txt \
    /usr/share/doc/stillroom/blood/
COPY static/ ./static/
COPY --from=dashboard-build /app/dist/*.js ./dist/
COPY --from=blood-build /usr/local/bin/stillroom /usr/local/bin/stillroom
USER stillroom
EXPOSE ${SERVER_PORT}
ENTRYPOINT ["stillroom"]
CMD ["serve"]
