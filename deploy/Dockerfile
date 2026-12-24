# syntax=docker/dockerfile:1.7
# Multi-stage headless build for ZaloRust 24/7 VPS Archiver Daemon (~15-25 MB RAM at runtime).
# Only compiles `zalo-daemon` (zalo-proto + zalo-store + zalo-sync) — zero GUI/X11/OpenGL deps.

FROM rust:1-slim-bookworm AS builder

RUN apt-get update && apt-get install -y --no-install-recommends \
        gcc \
        libc6-dev \
        ca-certificates \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src

# Copy full workspace so Cargo resolves workspace members cleanly while only compiling zalo-daemon
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

RUN cargo build --release -p zalo-daemon \
    && strip /src/target/release/zalorust-daemon

# ---------------------------------------------------------------------------
# Minimal runtime image
# ---------------------------------------------------------------------------
FROM debian:bookworm-slim AS runtime

RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates \
        tzdata \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --uid 1000 --shell /usr/sbin/nologin zalorust \
    && mkdir -p /data \
    && chown -R zalorust:zalorust /data

COPY --from=builder /src/target/release/zalorust-daemon /usr/local/bin/zalorust-daemon

USER zalorust
WORKDIR /data

ENV ZALORUST_DATA_DIR=/data
ENV RUST_LOG=info,zalo_proto=info,zalo_sync=info
ENV TZ=Asia/Ho_Chi_Minh

VOLUME ["/data"]

# Heartbeat file is refreshed every 30s by zalorust-daemon while healthy
HEALTHCHECK --interval=60s --timeout=5s --start-period=30s --retries=3 \
    CMD test -f /data/.heartbeat && find /data/.heartbeat -mmin -3 | grep -q . || exit 1

ENTRYPOINT ["/usr/local/bin/zalorust-daemon"]
CMD ["--daemon"]
