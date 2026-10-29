// MINILOUD site build: the Gvaste Pages drop-in builder for one consumer page.
//
//   node scripts/build-astro.mjs site.yaml ../docs /miniloud/
//
// Differences from the Gvaste Pages template's corpus builder:
// no examples, playground cases, template showcases or link favicons; public/ is rebuilt from
// scratch so removed assets never linger; `.nojekyll` is written so GitHub Pages serves `_astro/`;
// and the root page and its stylesheets use relative URLs, so the same output works at the
// GitHub Pages project path and on a local server rooted at docs/.
import { cpSync, existsSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { spawnSync } from "node:child_process";
import { postprocessDirectory } from "./postprocess-github-bootstrap.mjs";
import { syncVendor } from "./sync-vendor.mjs";

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const require = createRequire(import.meta.url);
const ASTRO_VERSION = require("astro/package.json").version;
const astroCli = join(dirname(require.resolve("astro/package.json")), "bin", "astro.mjs");
const [yamlArg = "site.yaml", outArg = "../docs", baseArg = "/miniloud/"] = process.argv.slice(2);
const yamlPath = resolve(ROOT, yamlArg);
const siteDir = dirname(yamlPath);
const outDir = resolve(ROOT, outArg);
const base = `/${String(baseArg).replace(/^\/+|\/+$/g, "")}/`.replace(/^\/\/$/, "/");

function run(script) {
  const result = spawnSync(process.execPath, [join(ROOT, "scripts", script)], { cwd: ROOT, stdio: "inherit" });
  if (result.status !== 0) process.exit(result.status ?? 1);
}

rmSync(join(ROOT, "public"), { recursive: true, force: true });
await syncVendor();
run("build-studio-manifest.mjs");

const result = spawnSync(process.execPath, [astroCli, "build"], {
  cwd: ROOT,
  stdio: "inherit",
  env: {
    ...process.env,
    GVASTE_ROOT: ROOT,
    GVASTE_SITE_YAML: yamlPath,
    GVASTE_ASTRO_OUT: outDir,
    GVASTE_ASTRO_BASE: base,
  },
});
if (result.error) throw result.error;
if (result.status !== 0) process.exit(result.status ?? 1);

if (existsSync(join(siteDir, "assets"))) {
  mkdirSync(join(outDir, "assets"), { recursive: true });
  cpSync(join(siteDir, "assets"), join(outDir, "assets"), { recursive: true });
}
postprocessDirectory(outDir);
writeFileSync(join(outDir, ".nojekyll"), "");

// The root page sits at the top of the output: `${base}x` and `./x` name the same file there.
// 404.html keeps the absolute base, since GitHub Pages serves it at any depth.
if (base !== "/") {
  const index = join(outDir, "index.html");
  writeFileSync(index, readFileSync(index, "utf8").replaceAll(`="${base}`, '="./'));
  const astroDir = join(outDir, "_astro");
  for (const name of existsSync(astroDir) ? readdirSync(astroDir) : []) {
    if (!name.endsWith(".css")) continue;
    const file = join(astroDir, name);
    writeFileSync(file, readFileSync(file, "utf8").replaceAll(`url(${base}_astro/`, "url(./"));
  }
}

console.log(`Astro ${ASTRO_VERSION} rendered ${relative(ROOT, yamlPath)} -> ${relative(ROOT, outDir)} (base ${base})`);
