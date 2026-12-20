import { cpSync, mkdirSync } from "node:fs";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { build } from "esbuild";
import { bundleHeroShade } from "./bundle-hero-shade.mjs";
import { FIRST_PARTY_RUNTIME } from "../kit/runtime-assets.mjs";

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const GSAP_SRC = join(ROOT, "node_modules", "gsap", "dist");
const DEST = join(ROOT, "kit", "vendor");
const PUBLIC = join(ROOT, "public");
const PUBLIC_VENDOR = join(PUBLIC, "vendor");
const GSAP_FILES = ["gsap.min.js", "ScrollToPlugin.min.js", "ScrollTrigger.min.js"];

export async function syncVendor() {
  mkdirSync(DEST, { recursive: true });
  mkdirSync(PUBLIC_VENDOR, { recursive: true });
  await bundleHeroShade();
  // Keep the browser entry stable across changes to Pretext's internal modules.
  await build({
    absWorkingDir: ROOT,
    stdin: {
      contents: 'export { prepareWithSegments, measureLineStats, measureNaturalWidth } from "@chenglou/pretext";',
      resolveDir: ROOT,
    },
    outfile: join(DEST, "pretext", "layout.js"),
    bundle: true,
    format: "esm",
    target: "es2022",
    minify: true,
  });
  for (const [from, to] of FIRST_PARTY_RUNTIME) {
    cpSync(join(ROOT, from), join(ROOT, to));
  }
  for (const file of GSAP_FILES) {
    cpSync(join(GSAP_SRC, file), join(DEST, file));
  }

  // The Astro engine serves runtime assets from public/ so they are available
  // in `astro dev` and copied verbatim into the static output by `astro build`.
  cpSync(join(ROOT, "kit", "js", "app.js"), join(PUBLIC, "app.js"));
  cpSync(join(ROOT, "kit", "noise.svg"), join(PUBLIC, "noise.svg"));
  const runtime = FIRST_PARTY_RUNTIME.map(([, to]) => relative(DEST, join(ROOT, to)));
  const files = [...runtime, ...GSAP_FILES, "hero-shade.js", "pretext/layout.js"];
  for (const file of files) {
    cpSync(join(DEST, file), join(PUBLIC_VENDOR, file));
  }
  console.log("Synced site scripts, styles and vendor bundles");
}

const isCli = process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isCli) await syncVendor();
