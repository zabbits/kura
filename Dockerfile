# Build from the Afilmory repository root with -f luma/Dockerfile.
FROM node:26-trixie-slim AS node
WORKDIR /src
RUN npm install --global pnpm@12.3.2

FROM node AS web
COPY package.json pnpm-lock.yaml pnpm-workspace.yaml tsconfig.json site.config.ts env.ts ./
COPY packages/ packages/
COPY apps/web/ apps/web/
COPY scripts/ scripts/
COPY locales/ locales/
COPY patches/ patches/
RUN --mount=type=cache,target=/pnpm/store \
    pnpm install --store-dir=/pnpm/store --network-concurrency=8 --ignore-scripts --frozen-lockfile \
    --filter '@afilmory/web...' --filter '@afilmory/monorepo...'
RUN --mount=type=bind,source=luma/scripts,target=/src/luma/scripts node luma/scripts/gallery.mjs

FROM node AS dashboard
WORKDIR /src/luma/dashboard
COPY luma/dashboard/package.json luma/dashboard/pnpm-lock.yaml luma/dashboard/pnpm-workspace.yaml ./
RUN --mount=type=cache,target=/pnpm/store \
    pnpm install --store-dir=/pnpm/store --network-concurrency=8 --ignore-scripts --frozen-lockfile
COPY luma/dashboard/ ./
RUN pnpm build

FROM rust:1.95-slim-trixie AS server
WORKDIR /src
RUN apt-get -o Acquire::Retries=4 update && apt-get -o Acquire::Retries=4 install -y --no-install-recommends build-essential cmake pkg-config \
    && rm -r /var/lib/apt/lists/*
COPY luma/Cargo.toml luma/Cargo.lock ./
RUN --mount=type=bind,source=luma/src,target=/src/src \
    --mount=type=bind,source=luma/migrations,target=/src/migrations \
    --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked --bin luma && cp target/release/luma /usr/local/bin/luma

FROM debian:trixie-slim AS runtime
RUN apt-get -o Acquire::Retries=4 update && apt-get -o Acquire::Retries=4 install -y --no-install-recommends \
      ca-certificates curl libvips-tools libimage-exiftool-perl libheif-plugin-libde265 libheif-plugin-aomdec \
    && rm -r /var/lib/apt/lists/* \
    && install -d -m 0700 -o 10001 -g 10001 /data /photos

FROM runtime
WORKDIR /app
COPY --from=server /usr/local/bin/luma /usr/local/bin/luma
COPY --from=web /src/luma/dist/gallery/ /app/dist/gallery/
COPY --from=dashboard /src/luma/dist/dashboard/ /app/dist/dashboard/
ENV LUMA_BIND=0.0.0.0:8080 LUMA_DATA=/data LUMA_PHOTOS=/photos LUMA_WEB=/app/dist
USER 10001:10001
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=4s --start-period=15s --retries=3 CMD ["curl", "-fsS", "http://127.0.0.1:8080/healthz"]
ENTRYPOINT ["/usr/local/bin/luma"]
