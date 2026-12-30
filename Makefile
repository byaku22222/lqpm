.PHONY: check demo

check:
	cargo fmt --all -- --check
	cargo clippy --workspace --locked --all-targets -- -D warnings
	cargo test --workspace --locked
	cargo build --workspace --locked
	python3 tests/smoke.py
	python3 -m unittest discover -s tests -p 'test_*.py'

demo:
	cargo build --locked -p lqpm-indexer
	python3 fixtures/demo.py
	python3 -m registry.probe --index web/public/api/v1/index.json --output web/public/api/v1/status.json
