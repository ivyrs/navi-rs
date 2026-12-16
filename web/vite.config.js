import { defineConfig } from "vite";

export default defineConfig({
  server: {
    host: "127.0.0.1",
    port: 5173,
    allowedHosts: [".ts.net"],
    proxy: {
      "/api/ws": {
        target: "ws://127.0.0.1:3000",
        ws: true,
      },
      "/api": "http://127.0.0.1:3000",
    },
  },
});
