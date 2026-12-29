FROM node:26-trixie-slim AS node
WORKDIR /src
RUN npm install --global pnpm@12.3.2

FROM node AS web
COPY gallery/fetch.mjs gallery/upstream.json gallery/
RUN node gallery/fetch.mjs
RUN --mount=type=cache,target=/pnpm/store \
    cd .cache/afilmory/* && \
    pnpm install --store-dir=/pnpm/store --network-concurrency=8 --ignore-scripts --frozen-lockfile \
    --filter '@afilmory/web...' --filter '@afilmory/monorepo...'
COPY gallery/build.mjs gallery/
RUN node gallery/build.mjs

FROM node AS dashboard
WORKDIR /src/dashboard
COPY dashboard/package.json dashboard/pnpm-lock.yaml dashboard/pnpm-workspace.yaml ./
RUN --mount=type=cache,target=/pnpm/store \
    pnpm install --store-dir=/pnpm/store --network-concurrency=8 --ignore-scripts --frozen-lockfile
COPY dashboard/ ./
RUN pnpm build

FROM rust:1.95-slim-trixie AS server
WORKDIR /src
RUN apt-get -o Acquire::Retries=4 update && apt-get -o Acquire::Retries=4 install -y --no-install-recommends build-essential cmake pkg-config \
    && rm -r /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
RUN --mount=type=bind,source=src,target=/src/src \
    --mount=type=bind,source=migrations,target=/src/migrations \
    --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked --bin kura && cp target/release/kura /usr/local/bin/kura

FROM debian:trixie-slim AS runtime
RUN apt-get -o Acquire::Retries=4 update && apt-get -o Acquire::Retries=4 install -y --no-install-recommends \
      ca-certificates curl libvips-tools libimage-exiftool-perl libheif-plugin-libde265 libheif-plugin-aomdec \
    && rm -r /var/lib/apt/lists/* \
    && install -d -m 0700 -o 10001 -g 10001 /data /photos

FROM runtime
WORKDIR /app
COPY LICENSE THIRD_PARTY_NOTICES ./
COPY --from=server /usr/local/bin/kura /usr/local/bin/kura
COPY --from=web /src/dist/gallery/ /app/dist/gallery/
COPY --from=dashboard /src/dist/dashboard/ /app/dist/dashboard/
ENV KURA_BIND=0.0.0.0:8080 KURA_DATA=/data KURA_PHOTOS=/photos KURA_WEB=/app/dist
USER 10001:10001
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=4s --start-period=15s --retries=3 CMD ["curl", "-fsS", "http://127.0.0.1:8080/healthz"]
ENTRYPOINT ["/usr/local/bin/kura"]
