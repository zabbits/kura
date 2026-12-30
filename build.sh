#!/bin/sh
set -eu
cd "$(dirname "$0")"

pnpm=$(node -p "require('./dashboard/package.json').packageManager")
afilmory=$(node gallery/fetch.mjs)
npx --yes "$pnpm" --dir "$afilmory" install --ignore-scripts --frozen-lockfile \
  --filter '@afilmory/web...' --filter '@afilmory/monorepo...'
node gallery/build.mjs

npx --yes "$pnpm" --dir dashboard install --ignore-scripts --frozen-lockfile
npx --yes "$pnpm" --dir dashboard build

cargo build --release --locked
