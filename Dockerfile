FROM node:24.15.0-bookworm-slim@sha256:4e6b70dd6cbfc88c8157ba19aa3d9f9cce6ba4703576d55459e45efcbc9c5f5d AS dashboard-deps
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

FROM rust:1.99.0-bookworm@sha256:114c7a4425406451c2866b6aafe69fe29b1b298832db1277d411ac73c82d04d6 AS rust-deps
WORKDIR /app
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY src/ ./src/
RUN cargo fetch --locked
COPY database/ ./database/
COPY static/ ./static/
COPY --from=dashboard-build /app/dist/*.js ./dist/

FROM rust-deps AS rust-check
COPY tests/ ./tests/
COPY worker/tests/fixtures/ ./worker/tests/fixtures/
RUN --network=none cargo fmt --all -- --check && \
    cargo clippy --workspace --all-targets --all-features --frozen -- -D warnings && \
    cargo test --workspace --all-features --frozen

FROM rust-deps AS rust-build
ARG TARGETARCH
RUN --network=none --mount=type=cache,id=cargo-target-${TARGETARCH},target=/app/target \
    cargo build --release --frozen --bin stillroom && install target/release/stillroom /usr/local/bin/stillroom

FROM ghcr.io/astral-sh/uv:0.13.4@sha256:9f130421e930bfbdc563c00740466603f8723158e90297d07957c2294640262b AS uv

FROM python:3.12.13-slim-bookworm@sha256:4766d8b510c428e595d74b9cc5bbb2fae8e26316fffb4adc89908d79aacd58a2 AS python-base
RUN apt-get update && \
    apt-get install -y --no-install-recommends libgomp1 && \
    rm -rf /var/lib/apt/lists/*
WORKDIR /app
ENV PATH=/opt/venv/bin:$PATH \
    PYTHONDONTWRITEBYTECODE=1 \
    PYTHONUNBUFFERED=1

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
COPY worker/*.py ./worker/
COPY LICENSE static/fonts/OFL.txt /usr/share/doc/stillroom/
COPY worker/licenses/ /usr/share/doc/stillroom/models/
COPY --from=rust-build /usr/local/bin/stillroom /usr/local/bin/stillroom
USER stillroom
EXPOSE ${SERVER_PORT}
ENTRYPOINT ["stillroom"]
CMD ["serve"]
