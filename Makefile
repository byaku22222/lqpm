.PHONY: check demo

check:
	cargo fmt --all -- --check
	cargo clippy --workspace --locked --all-targets -- -D warnings
	cargo test --workspace --locked
	cargo build --workspace --locked
	python3 tests/smoke.py

demo:
	cargo build --locked -p lqpm-indexer
	python3 fixtures/demo.py
