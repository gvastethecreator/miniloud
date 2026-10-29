import { existsSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import type { APIRoute } from "astro";
import { faviconSvg, loadYaml } from "../../kit/engine.mjs";

const SITE_YAML_ENV = "GVASTE_SITE_Y" + "AML";

// brand.favicon (an SVG file next to site.yaml) wins; otherwise the initials mark.
export const GET: APIRoute = () => {
  const yamlPath = resolve(process.cwd(), process.env[SITE_YAML_ENV] ?? "site.yaml");
  const site = loadYaml(yamlPath);
  const file = site?.brand?.favicon ? resolve(dirname(yamlPath), String(site.brand.favicon)) : "";
  const body = file && existsSync(file) ? readFileSync(file, "utf8") : faviconSvg(String(site?.brand?.initials ?? "GP"));
  return new Response(body, {
    headers: { "Content-Type": "image/svg+xml" },
  });
};
