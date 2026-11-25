import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    // Rustのビルド出力をViteが監視するとEBUSYで落ちるため除外
    watch: { ignored: ["**/src-tauri/**"] },
  },
});
