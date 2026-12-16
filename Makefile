PREFIX ?= $(HOME)/.local

build:
	cargo build --release --workspace

install: build
	install -Dm755 target/release/ear-cli $(PREFIX)/bin/ear-cli
	install -Dm755 target/release/ear $(PREFIX)/bin/ear

# Tests build ear-cli with the test-only forbid-real-player feature; the
# normal build afterwards leaves target/debug with binaries that can play.
# It runs even when a test fails, and the tests' exit status is kept.
test:
	cargo test --workspace; status=$$?; cargo build --workspace && exit $$status

# Run before a release: fails if a normal build would carry the test-only
# forbid-real-player feature (and so could not play).
release-check:
	scripts/check-release-can-play.sh

clean:
	cargo clean

.PHONY: build install test release-check clean
