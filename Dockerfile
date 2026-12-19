# syntax=docker/dockerfile:1

FROM node:22-bookworm AS frontend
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
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=builder /src/target/release/alldebrid-downloader /app/alldebrid-downloader
ENV AD_DATA_DIR=/data
ENV AD_LISTEN_ADDR=0.0.0.0
# Aucun mot de passe n'est embarqué dans l'image : fournir AD_ADMIN_PASSWORD
# ou AD_ADMIN_PASSWORD_FILE au runtime (--env-file .env / Docker secret).
# Sans secret, un mot de passe aléatoire est généré au premier démarrage.
ENV AD_ADMIN_USERNAME=admin
RUN mkdir -p /data /downloads
VOLUME ["/data", "/downloads"]
EXPOSE 3000
ENTRYPOINT ["/app/alldebrid-downloader"]
