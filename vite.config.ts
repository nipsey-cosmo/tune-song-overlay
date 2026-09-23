import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// Tauri expects a fixed dev port and owns the terminal output.
export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: { port: 1420, strictPort: true, watch: { ignored: ["**/src-tauri/**"] } },
  build: {
    target: "chrome120", // WebView2 is evergreen Chromium
    // One HTML entry per window. The app window (app.html) joins in M5.
    rollupOptions: { input: { overlay: "overlay.html" } },
  },
});
