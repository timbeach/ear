PREFIX ?= $(HOME)/.local

build:
	cargo build --release --workspace

install: build
	install -Dm755 target/release/ear-cli $(PREFIX)/bin/ear-cli
	install -Dm755 target/release/ear $(PREFIX)/bin/ear

test:
	cargo test

clean:
	cargo clean

.PHONY: build install test clean
