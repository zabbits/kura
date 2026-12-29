SHELL := /bin/sh
PNPM ?= $(if $(shell command -v pnpm),pnpm,npx --yes pnpm@12.3.2)
CARGO ?= cargo
AFILMORY = .cache/afilmory/$(shell node -p "require('./gallery/upstream.json').revision")
EXIFTOOL_PATH ?= $(or $(shell command -v exiftool),$(abspath $(firstword $(wildcard $(AFILMORY)/node_modules/.pnpm/exiftool-vendored.pl*/node_modules/exiftool-vendored.pl/bin/exiftool))),exiftool)
export EXIFTOOL_PATH

.PHONY: all install web gallery gallery-update dashboard server run serve check test browser test-s3
all: web server

install:
	node gallery/fetch.mjs
	cd $(AFILMORY) && $(PNPM) install --ignore-scripts --frozen-lockfile --filter '@afilmory/web...' --filter '@afilmory/monorepo...'
	cd dashboard && $(PNPM) install --ignore-scripts --frozen-lockfile

web: gallery dashboard

gallery:
	node gallery/build.mjs

gallery-update:
	node gallery/fetch.mjs --update "$(REV)"
	$(MAKE) install

dashboard:
	cd dashboard && $(PNPM) build

server:
	$(CARGO) build --release --locked

run: all

run serve:
	./target/release/kura

test:
	$(CARGO) test --locked

test-s3:
	$(CARGO) test --locked --test server s3_library -- --ignored

browser: web
	$(CARGO) build --locked
	cd dashboard && node --test tests/gallery.test.mjs

check: web test
	$(CARGO) fmt --check
	$(CARGO) clippy --all-targets --locked -- -D warnings
	$(AFILMORY)/node_modules/.bin/eslint --config $(AFILMORY)/eslint.config.mjs --max-warnings=0 dashboard/src dashboard/tests dashboard/vite.config.ts gallery
