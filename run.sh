#!/bin/sh
set -eu
cd "$(dirname "$0")"

if [ -z "${EXIFTOOL_PATH:-}" ] && ! command -v exiftool >/dev/null; then
  revision=$(node -p "require('./gallery/upstream.json').revision")
  export EXIFTOOL_PATH="$PWD/.cache/afilmory/$revision/node_modules/.pnpm/node_modules/exiftool-vendored.pl/bin/exiftool"
fi

exec "${CARGO_TARGET_DIR:-target}/release/kura"
