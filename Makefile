INSTALL_DIR ?= $(HOME)/.local/bin
BINARY      := sasurahime

VERSION := $(shell grep '^version' Cargo.toml | cut -d'"' -f2)
TAG     := v$(VERSION)

.PHONY: build test test-nextest lint fmt install uninstall clean publish release release-tag \
        release-github tap-update check-deps outdated audit msrv \
        build-gui release-gui app run-gui icon install-app check e2e ci

build:
	cargo build --release

# --workspace since the Tauri GUI joined the workspace (gui/src-tauri,
# PBI 2026-12-04-06): plain `cargo test` at the root no longer covers it.
test:
	cargo test --workspace

test-nextest:
	@if command -v cargo-nextest >/dev/null 2>&1; then \
		cargo nextest run --workspace --retries 2; \
		nextest_status=$$?; \
		cargo test --doc --workspace; \
		doc_status=$$?; \
		if [ $$nextest_status -ne 0 ] || [ $$doc_status -ne 0 ]; then \
			echo "test-nextest: nextest=$$nextest_status doc=$$doc_status"; \
			exit 1; \
		fi; \
	else \
		echo "⚠️   cargo-nextest not installed."; \
		echo "    Install: cargo install cargo-nextest --locked"; \
	fi

lint:
	cargo fmt --check
	cargo clippy --tests -- -D warnings

fmt:
	cargo fmt

install: build
	@mkdir -p $(INSTALL_DIR)
	cp target/release/$(BINARY) $(INSTALL_DIR)/$(BINARY)
	@echo "Installed to $(INSTALL_DIR)/$(BINARY)"

uninstall:
	rm -f $(INSTALL_DIR)/$(BINARY)
	@echo "Removed $(INSTALL_DIR)/$(BINARY)"

clean:
	cargo clean

publish:
	cargo publish

# Full release: gates, tag, GitHub release, crates.io, Homebrew tap.
release: lint test build release-tag release-github publish tap-update

release-tag:
	git tag $(TAG)
	git push origin $(TAG)

release-github:
	awk '/^## \[$(VERSION)\]/{f=1;next} /^## \[/{f=0} f' CHANGELOG.md | \
		gh release create $(TAG) --repo armaniacs/sasurahime \
		--title "sasurahime $(TAG)" --notes-file -

tap-update:
	scripts/update-tap.sh $(TAG)

# ── Dependency checks ────────────────────────────────────────────────────

check-deps: outdated audit
	@echo "✅ All dependency checks passed"

outdated:
	@echo "=== Checking outdated dependencies ==="
	@if command -v cargo-outdated >/dev/null 2>&1; then \
		cargo outdated --root-deps-only; \
	else \
		echo "⚠️   cargo-outdated not installed."; \
		echo "    Install: cargo install cargo-outdated"; \
	fi

audit:
	@echo "=== Checking security advisories ==="
	@if command -v cargo-audit >/dev/null 2>&1; then \
		cargo audit; \
	else \
		echo "⚠️   cargo-audit not installed."; \
		echo "    Install: cargo install cargo-audit"; \
	fi

msrv:
	@echo "=== Checking MSRV compatibility ==="
	@if command -v cargo-msrv >/dev/null 2>&1; then \
		cargo msrv; \
	else \
		echo "⚠️   cargo-msrv not installed."; \
		echo "    Install: cargo install cargo-msrv"; \
	fi

# ── GUI (Tauri, zero-build frontend — npm not required) ──────────────────

build-gui:
	cargo build -p sasurahime-gui

release-gui:
	cargo build --release -p sasurahime-gui

app:
	./scripts/build-macos-app.sh

run-gui:
	cargo run -p sasurahime-gui

icon:
	python3 scripts/generate-icon.py

install-app:
	ditto dist/sasurahime.app /Applications/sasurahime.app

# Strict gate: workspace-wide fmt/clippy plus frontend and script syntax.
# Mirrored by ci.yml; `lint` stays the lighter legacy check.
check:
	cargo fmt --all -- --check
	cargo clippy --workspace --all-targets -- -D warnings
	node --check gui/dist/app.js
	node --check gui/dist/run-gate.js
	node --check gui/dist/run-outcome.js
	bash -n scripts/*.sh

# CLI integration tests (cargo test --workspace) + GUI e2e (bundle build).
e2e: test
	./scripts/e2e-gui.sh

# What CI runs (ci.yml mirrors these steps).
ci: check test e2e
