# syntax=docker/dockerfile:1.7

# Stage 1: Build React + Vite + Tailwind frontend on the build host (avoids QEMU overhead on multi-arch)
FROM --platform=$BUILDPLATFORM node:22-alpine AS web-builder
WORKDIR /src/web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/ ./
RUN npm run build

# Stage 2: Cross-compile single static-asset-embedded Rust binary (`burl`) natively on $BUILDPLATFORM
# Avoids slow/memory-heavy QEMU emulation during `cargo build --release` on multi-arch builds.
FROM --platform=$BUILDPLATFORM rust:1-bookworm AS rust-builder
ARG TARGETARCH
ARG BUILDARCH
ARG CARGO_BUILD_JOBS=4
ENV CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS}
WORKDIR /src
RUN if [ "$TARGETARCH" != "$BUILDARCH" ]; then \
        case "$TARGETARCH" in \
            arm64) \
                apt-get update && apt-get install -y --no-install-recommends gcc-aarch64-linux-gnu libc6-dev-arm64-cross \
                && rm -rf /var/lib/apt/lists/* \
                && rustup target add aarch64-unknown-linux-gnu ;; \
            amd64) \
                apt-get update && apt-get install -y --no-install-recommends gcc-x86-64-linux-gnu libc6-dev-amd64-cross \
                && rm -rf /var/lib/apt/lists/* \
                && rustup target add x86_64-unknown-linux-gnu ;; \
            *) echo "Unsupported cross TARGETARCH=$TARGETARCH" >&2; exit 1 ;; \
        esac; \
    fi
COPY Cargo.toml Cargo.lock ./
COPY crates/ ./crates/
COPY --from=web-builder /src/web/dist ./web/dist
RUN if [ "$TARGETARCH" = "$BUILDARCH" ]; then \
        CARGO_PROFILE_RELEASE_STRIP=symbols cargo build --release --locked -p burl-server \
        && cp target/release/burl /usr/local/bin/burl-out; \
    else \
        case "$TARGETARCH" in \
            amd64) RUST_TARGET="x86_64-unknown-linux-gnu" ;; \
            arm64) RUST_TARGET="aarch64-unknown-linux-gnu" ;; \
            *) echo "Unsupported TARGETARCH=$TARGETARCH" >&2; exit 1 ;; \
        esac; \
        CARGO_PROFILE_RELEASE_STRIP=symbols \
        CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc \
        AR_aarch64_unknown_linux_gnu=aarch64-linux-gnu-ar \
        CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
        CC_x86_64_unknown_linux_gnu=x86_64-linux-gnu-gcc \
        AR_x86_64_unknown_linux_gnu=x86_64-linux-gnu-ar \
        CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc \
        cargo build --release --locked -p burl-server --target "$RUST_TARGET" \
        && cp "target/${RUST_TARGET}/release/burl" /usr/local/bin/burl-out; \
    fi

# Stage 3: Minimal production runtime
FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    curl \
    git \
    openssh-client \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --uid 10001 --shell /bin/bash burl

COPY --from=docker:27-cli /usr/local/bin/docker /usr/local/bin/docker
COPY --from=rust-builder /usr/local/bin/burl-out /usr/local/bin/burl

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
