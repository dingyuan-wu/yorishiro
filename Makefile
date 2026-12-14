APP := target/release/bundle/macos/Yorishiro.app

.PHONY: dev build install test check desktop-test

# 开发：起前端和应用，改前端即时生效，改 Rust 自动重编重启
dev: node_modules
	pnpm tauri dev

# 打包成 .app（不出 dmg，快一些）
build: node_modules
	pnpm tauri build --bundles app
	@if codesign -dv "$(APP)" 2>&1 | grep -q '^Signature=adhoc'; then codesign --force --sign - "$(APP)"; fi
	codesign --verify --deep --strict "$(APP)"

# 打包并装到 /应用程序，替换旧版本
install: build
	python3 scripts/install.py "$(APP)" /Applications
	@echo "已安装到 /Applications/Yorishiro.app"

test: node_modules
	cargo test --workspace --locked
	pnpm exec tsc --noEmit

node_modules: package.json pnpm-lock.yaml
	pnpm install --frozen-lockfile
	@touch node_modules


check: test
	cargo clippy --workspace --locked --all-targets -- -D warnings
	cargo fmt --all -- --check
	python3 mflux-server/test_server.py
	python3 tests/prompts.py
	python3 tests/install.py
	pnpm build:frontend

desktop-test: node_modules
	pnpm test:desktop

.PHONY: release-check
release-check:
	python3 scripts/release_check.py "$(APP)"
