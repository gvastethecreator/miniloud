import { defineConfig } from "astro/config";

export default defineConfig({
  output: "static",
  outDir: process.env.GVASTE_ASTRO_OUT ?? "./docs",
  base: process.env.GVASTE_ASTRO_BASE ?? "/",
  build: {
    format: "directory",
  },
});
