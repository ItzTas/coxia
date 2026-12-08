.PHONY: check test test-integration hooks

check:
	cargo fmt --check
	cargo clippy --all-targets -- -D warnings
	cargo test

test:
	cargo test

test-integration:
	cargo test -- --ignored --test-threads=1

hooks:
	git config core.hooksPath .githooks
