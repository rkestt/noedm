import { defineConfig } from "vite";
import { svelte } from "@sveltejs/vite-plugin-svelte";

// Tauri expects a fixed port and must not fall back to another one.
export default defineConfig({
  plugins: [svelte()],
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    // Pre-transform the app graph at startup so svelte's virtual-css load
    // finds the parent module's cached css meta. Without this, cold starts
    // on this slow filesystem race the parallel browser requests and log
    // "failed to load virtual css module ... BandwidthControl/Sparkline".
    warmup: {
      clientFiles: ["./src/main.ts", "./index.html"],
    },
  },
  envPrefix: ["VITE_", "TAURI_"],
  build: {
    target: "esnext",
    sourcemap: false,
  },
});
