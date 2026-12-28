SHELL := /bin/sh
PNPM ?= pnpm
CARGO ?= cargo
EXIFTOOL_PATH ?= $(or $(shell command -v exiftool),$(abspath $(firstword $(wildcard ../node_modules/.pnpm/exiftool-vendored.pl*/node_modules/exiftool-vendored.pl/bin/exiftool))),exiftool)
export EXIFTOOL_PATH

.PHONY: all install web gallery dashboard server run serve check test browser
all: web server

install:
	cd .. && $(PNPM) install --ignore-scripts --frozen-lockfile --filter '@afilmory/web...' --filter '@afilmory/monorepo...'
	cd dashboard && $(PNPM) install --ignore-scripts --frozen-lockfile

web: gallery dashboard

gallery:
	cd .. && node luma/scripts/gallery.mjs

dashboard:
	cd dashboard && $(PNPM) build

server:
	$(CARGO) build --release --locked

run: all

run serve:
	./target/release/luma

test:
	$(CARGO) test --locked

browser: web
	$(CARGO) build --locked
	cd dashboard && node --test tests/gallery.test.mjs

check: web test
	$(CARGO) fmt --check
	$(CARGO) clippy --all-targets --locked -- -D warnings
	cd .. && $(PNPM) exec eslint --max-warnings=0 luma/dashboard/src luma/dashboard/tests luma/dashboard/vite.config.ts luma/scripts
