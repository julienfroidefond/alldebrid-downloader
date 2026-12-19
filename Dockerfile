# syntax=docker/dockerfile:1

FROM rust:1-bookworm AS builder
# Re-runs apt layers when the build arg changes (see deploy.yml).
ARG APT_CACHE_BUST=0
# aws-lc-sys (rustls utilisé par reqwest 0.13) a besoin de cmake pour se compiler.
RUN echo "apt cache-bust: ${APT_CACHE_BUST}" \
    && apt-get update \
    && apt-get install -y --no-install-recommends cmake \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY Cargo.toml Cargo.lock* ./
RUN mkdir -p src && echo 'fn main() {}' > src/main.rs && cargo build --release --locked 2>/dev/null || cargo build --release
COPY src ./src
COPY assets ./assets
RUN touch src/main.rs && cargo build --release

FROM debian:bookworm-slim
ARG APT_CACHE_BUST=0
RUN echo "apt cache-bust: ${APT_CACHE_BUST}" \
    && apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=builder /src/target/release/alldebrid-downloader /app/alldebrid-downloader
ENV AD_DATA_DIR=/data
ENV AD_LISTEN_ADDR=0.0.0.0
RUN mkdir -p /data /downloads
VOLUME ["/data", "/downloads"]
EXPOSE 3000
ENTRYPOINT ["/app/alldebrid-downloader"]
