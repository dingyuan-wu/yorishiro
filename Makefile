APP := target/release/bundle/macos/Yorishiro.app

.PHONY: dev build install test

# 开发：起前端和应用，改前端即时生效，改 Rust 自动重编重启
dev: node_modules
	pnpm tauri dev

# 打包成 .app（不出 dmg，快一些）
build: node_modules
	pnpm tauri build --bundles app

# 打包并装到 /应用程序，替换旧版本
install: build
	rm -rf /Applications/Yorishiro.app
	cp -R $(APP) /Applications/
	@echo "已安装到 /Applications/Yorishiro.app"

test:
	cargo test --workspace
	pnpm exec tsc --noEmit

node_modules: package.json pnpm-lock.yaml
	pnpm install
	@touch node_modules
