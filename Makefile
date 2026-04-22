INSTALL_ROOT ?= $(HOME)/.local

.PHONY: install-local fmt test

install-local:
	cargo install --path . --root "$(INSTALL_ROOT)" --force

fmt:
	cargo fmt

test:
	cargo test
