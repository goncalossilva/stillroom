FROM node:26.15.0-trixie-slim@sha256:d1bc497dd8ceb2b022365a924f667bca16d1cfe64079911ede70f426a8346818 AS dashboard-deps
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

FROM rust:1.100.1-trixie@sha256:df62ac7989cb1de3fe91497ed50fdb5148534baafcb75bdabef0a5f7b965f7a2 AS rust-deps
WORKDIR /app
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
# Give Cargo a target without making the dependency layers depend on app sources.
RUN mkdir src && echo 'fn main() {}' > src/main.rs && cargo fetch --locked

FROM scratch AS rust-source
COPY src/ /src/
COPY database/ /database/
COPY worker/*.sql /worker/
COPY static/ /static/
COPY --from=dashboard-build /app/dist/*.js /dist/

# Keep compiled dependencies in exportable layers, but never reuse the placeholder
# binary or its fingerprints, even when the checked-out sources have older mtimes.
FROM rust-deps AS rust-check-deps
RUN --network=none cargo check --all-targets --all-features --frozen && \
    cargo test --all-features --frozen --no-run && \
    cargo clean --workspace --frozen && rm src/main.rs

FROM rust-check-deps AS rust-check
COPY --from=rust-source / ./
COPY tests/ ./tests/
COPY worker/tests/fixtures/ ./worker/tests/fixtures/
RUN --network=none cargo fmt --all -- --check && \
    cargo clippy --workspace --all-targets --all-features --frozen -- -D warnings && \
    cargo test --workspace --all-features --frozen

FROM rust-deps AS rust-build-deps
RUN --network=none cargo build --release --frozen --bin stillroom && \
    cargo clean --workspace --release --frozen && rm src/main.rs

FROM rust-build-deps AS rust-build
COPY --from=rust-source / ./
RUN --network=none cargo build --release --frozen --bin stillroom && \
    install target/release/stillroom /usr/local/bin/stillroom

FROM ghcr.io/astral-sh/uv:0.13.15@sha256:9e1afff0fa28872489c48436636abdb8b81f1a7cb4ad2052e73cb28b834f0027 AS uv

FROM python:3.14.11-slim-trixie@sha256:03d49e06b761277805c529646a538515c22d7b1e2240fc62b704b0e027a2ae2e AS python-base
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
COPY worker/*.py worker/*.sql ./worker/
COPY LICENSE static/fonts/OFL.txt /usr/share/doc/stillroom/
COPY worker/licenses/ /usr/share/doc/stillroom/models/
COPY --from=rust-build /usr/local/bin/stillroom /usr/local/bin/stillroom
USER stillroom
EXPOSE ${SERVER_PORT}
ENTRYPOINT ["stillroom"]
CMD ["serve"]
