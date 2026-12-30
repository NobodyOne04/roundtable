# roundtable — run `make help`.

.DEFAULT_GOAL := help
.PHONY: help build release run test snapshots fmt fmt-check lint layers audit check

help: ## Show this help
	@awk 'BEGIN {FS = ":.*##"} /^[a-zA-Z_-]+:.*##/ {printf "  \033[36m%-10s\033[0m %s\n", $$1, $$2}' $(MAKEFILE_LIST)

build: ## Debug build
	cargo build --locked

release: ## Release build: target/release/roundtable
	cargo build --release --locked

run: ## Run it (needs a real terminal); options: make run ARGS=--outside-repo
	cargo run --locked -- $(ARGS)

test: ## All tests, or the matching ones: make test T=handoff
	INSTA_UPDATE=no cargo test --locked $(T)

snapshots: ## Accept changed UI snapshots, then review the .snap diff
	INSTA_UPDATE=always cargo test --locked $(T)
	git status --short -- '*.snap'

fmt: ## Format the code
	cargo fmt

fmt-check: ## Fail if the code is not formatted
	cargo fmt --check

lint: ## Clippy, warnings are errors
	cargo clippy --all-targets --locked -- -D warnings

layers: ## Layer rule (ADR 0037), its self-test first
	scripts/check-layers.sh --self-test
	scripts/check-layers.sh

audit: ## Known vulnerabilities in Cargo.lock
	@command -v cargo-audit >/dev/null || { echo "cargo-audit is missing: cargo install --locked cargo-audit"; exit 1; }
	cargo audit

check: fmt-check lint layers test audit ## Everything CI's `check` job runs; do this before a push
