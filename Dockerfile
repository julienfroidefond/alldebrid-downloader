# syntax=docker/dockerfile:1

FROM node:26-bookworm AS frontend
WORKDIR /src/frontend
COPY frontend/package.json frontend/package-lock.json ./
RUN npm ci
COPY frontend ./
RUN npm run check && npm run build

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
COPY --from=frontend /src/frontend/dist ./frontend/dist
RUN touch src/main.rs && cargo build --release

FROM debian:bookworm-slim
ARG APT_CACHE_BUST=0
RUN echo "apt cache-bust: ${APT_CACHE_BUST}" \
    && apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates unar libarchive-tools \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=builder /src/target/release/alldebrid-downloader /app/alldebrid-downloader
ENV AD_DATA_DIR=/data
ENV AD_LISTEN_ADDR=0.0.0.0
# Aucun compte n'est embarqué dans l'image : fournir AD_ADMIN_USERNAME et
# AD_ADMIN_PASSWORD (ou AD_ADMIN_PASSWORD_FILE) au runtime.
# Utilisateur non-root à UID/GID fixes (1000) : les volumes montés sur /data et
# /downloads doivent lui appartenir (chown -R 1000:1000 sur l'hôte).
RUN groupadd --system --gid 1000 app \
    && useradd --system --uid 1000 --gid 1000 --home-dir /app --no-create-home --shell /usr/sbin/nologin app \
    && mkdir -p /data /downloads \
    && chown app:app /data /downloads \
    # Dossier par défaut (`./downloads` relatif à /app) : redirigé vers le volume
    # /downloads, sinon non inscriptible en non-root et perdu à la recréation.
    && ln -s /downloads /app/downloads
USER 1000:1000
EXPOSE 3000
ENTRYPOINT ["/app/alldebrid-downloader"]
