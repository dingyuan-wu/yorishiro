import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [react()],
  // 不清屏，免得盖住 Rust 的报错
  clearScreen: false,
  server: {
    // Tauri 需要固定端口；1430 避开 venus-whisper 的 1420
    port: 1430,
    strictPort: true,
    watch: { ignored: ["**/src-tauri/**", "**/crates/**", "**/target/**"] },
  },
});
