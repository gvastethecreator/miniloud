// Serves ../docs as GitHub Pages will: at /miniloud/ (and at / too, for a quick look).
//   node scripts/preview.mjs [port]   ->  http://127.0.0.1:8767/miniloud/
import { createReadStream, existsSync, statSync } from "node:fs";
import { createServer } from "node:http";
import { dirname, extname, join, normalize, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const DOCS = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..", "docs");
const BASE = "/miniloud/";
const PORT = Number(process.argv[2] ?? 8767);
const TYPES = {
  ".html": "text/html; charset=utf-8", ".css": "text/css", ".js": "text/javascript", ".mjs": "text/javascript",
  ".json": "application/json", ".svg": "image/svg+xml", ".png": "image/png", ".ico": "image/x-icon",
  ".mp3": "audio/mpeg", ".woff2": "font/woff2", ".txt": "text/plain",
};

createServer((req, res) => {
  let path = decodeURIComponent(new URL(req.url, "http://x").pathname);
  if (path === "/miniloud") path = BASE;
  if (path.startsWith(BASE)) path = `/${path.slice(BASE.length)}`;
  let file = normalize(join(DOCS, path));
  if (!file.startsWith(DOCS)) return res.writeHead(403).end();
  if (existsSync(file) && statSync(file).isDirectory()) file = join(file, "index.html");
  if (!existsSync(file)) {
    res.writeHead(404, { "Content-Type": TYPES[".html"] });
    return createReadStream(join(DOCS, "404.html")).pipe(res);
  }
  res.writeHead(200, { "Content-Type": TYPES[extname(file)] ?? "application/octet-stream", "Cache-Control": "no-store" });
  createReadStream(file).pipe(res);
}).listen(PORT, "127.0.0.1", () => console.log(`http://127.0.0.1:${PORT}${BASE}`));
