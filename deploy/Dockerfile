# syntax=docker/dockerfile:1.7

# Stage 1: Build React + Vite + Tailwind frontend on the build host (avoids QEMU overhead on multi-arch)
FROM --platform=$BUILDPLATFORM node:22-alpine AS web-builder
WORKDIR /src/web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/ ./
RUN npm run build

# Stage 2: Build single static-asset-embedded Rust binary (`burl`)
FROM rust:1-bookworm AS rust-builder
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates/ ./crates/
COPY --from=web-builder /src/web/dist ./web/dist
RUN cargo build --release --locked -p burl-server

# Stage 3: Minimal production runtime
FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    curl \
    git \
    openssh-client \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --uid 10001 --shell /bin/bash burl

COPY --from=rust-builder /src/target/release/burl /usr/local/bin/burl

RUN mkdir -p /data /workspace && chown -R burl:burl /data /workspace
USER burl
WORKDIR /workspace

ENV BURL_HOST=0.0.0.0 \
    BURL_PORT=3080 \
    BURL_DATA_DIR=/data

EXPOSE 3080

HEALTHCHECK --interval=15s --timeout=3s --start-period=5s --retries=3 \
    CMD curl -fsS http://127.0.0.1:3080/api/v1/health || exit 1

ENTRYPOINT ["/usr/local/bin/burl", "serve"]
