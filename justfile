pnpm := env("PNPM", `command -v pnpm || echo 'npx --yes pnpm@12.3.2'`)
cargo := env("CARGO", "cargo")
afilmory := ".cache/afilmory/" + `node -p "require('./gallery/upstream.json').revision"`

# Prefer the system ExifTool, then the copy installed with Afilmory.
export EXIFTOOL_PATH := env("EXIFTOOL_PATH", shell('''
    command -v exiftool && exit
    for file in "$PWD/$1"/node_modules/.pnpm/exiftool-vendored.pl@*/node_modules/exiftool-vendored.pl/bin/exiftool; do
        if [ -x "$file" ]; then echo "$file"; exit; fi
    done
    echo exiftool
''', afilmory))

all: web server

install:
    node gallery/fetch.mjs
    cd {{ afilmory }} && {{ pnpm }} install --ignore-scripts --frozen-lockfile --filter '@afilmory/web...' --filter '@afilmory/monorepo...'
    cd dashboard && {{ pnpm }} install --ignore-scripts --frozen-lockfile

web: gallery dashboard

gallery:
    node gallery/build.mjs

gallery-update revision:
    node gallery/fetch.mjs --update {{ quote(revision) }}
    {{ just_executable() }} install

dashboard:
    cd dashboard && {{ pnpm }} build

server:
    {{ cargo }} build --release --locked

run: all serve

serve:
    ./target/release/kura

test:
    {{ cargo }} test --locked

test-s3:
    {{ cargo }} test --locked --test server s3_library -- --ignored

browser: web
    {{ cargo }} build --locked
    cd dashboard && node --test tests/*.test.mjs

check: web test
    {{ cargo }} fmt --check
    {{ cargo }} clippy --all-targets --locked -- -D warnings
    {{ afilmory }}/node_modules/.bin/eslint --config {{ afilmory }}/eslint.config.mjs --max-warnings=0 dashboard/src dashboard/tests dashboard/vite.config.ts gallery
