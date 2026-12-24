import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

// The server embeds `dist/` and serves it under `/console/`. Its content security policy allows
// only same-origin files: nothing is inlined as a `data:` address.
export default defineConfig({
  base: "/console/",
  plugins: [react(), tailwindcss()],
  build: { assetsInlineLimit: 0, chunkSizeWarningLimit: 1500, modulePreload: { polyfill: false } },
  server: { fs: { allow: [".."] } },
});
