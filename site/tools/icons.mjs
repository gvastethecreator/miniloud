// Favicons and the social image, rendered from the brand drawings with resvg (anti-aliased).
//
//   node tools/icons.mjs
//
// Reads assets/brand/icon.svg and logo.svg (copies of brand/miniloud-icon.svg and
// miniloud-logo.svg) and the Inter faces the plugin embeds (crates/ui/assets/fonts). Writes
// assets/icons/: favicon.svg, favicon.ico (16, 32, 48), icon-32.png, icon-192.png, icon-512.png,
// apple-touch-icon.png (180), and assets/og.png (1200 x 630).
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { Resvg } from "@resvg/resvg-js";

const SITE = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const FONTS = resolve(SITE, "..", "crates", "ui", "assets", "fonts");
const OUT = join(SITE, "assets", "icons");
const SURFACE = "#080808";

const inner = (file) =>
  readFileSync(join(SITE, "assets", "brand", file), "utf8")
    .replace(/<\?xml[^>]*>/, "")
    .replace(/^[\s\S]*?<svg[^>]*>/, "")
    .replace(/<\/svg>\s*$/, "");
const icon = inner("icon.svg");
const logo = inner("logo.svg");
const ICON_W = 488.93;
const ICON_H = 403.3;
const LOGO_W = 1788.26;
const LOGO_H = 403.3;

/** The creature on the brand surface, `fill` of the square wide; `radius` 0 for a full square. */
function square(size, fill, radius) {
  const s = (fill * size) / ICON_W;
  const x = (size - ICON_W * s) / 2;
  const y = (size - ICON_H * s) / 2 + size * 0.02;
  return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${size} ${size}" width="${size}" height="${size}">
<rect width="${size}" height="${size}" rx="${radius}" fill="${SURFACE}"/>
<g transform="translate(${x.toFixed(3)} ${y.toFixed(3)}) scale(${s.toFixed(5)})">${icon}</g>
</svg>`;
}

function png(svg, width) {
  return new Resvg(svg, {
    fitTo: { mode: "width", value: width },
    font: { loadSystemFonts: false, fontFiles: ["Regular", "Medium", "SemiBold"].map((f) => join(FONTS, `Inter-${f}-subset.ttf`)), defaultFontFamily: "Inter" },
  })
    .render()
    .asPng();
}

function ico(images) {
  const header = Buffer.alloc(6 + 16 * images.length);
  header.writeUInt16LE(0, 0);
  header.writeUInt16LE(1, 2);
  header.writeUInt16LE(images.length, 4);
  let offset = header.length;
  images.forEach(({ size, data }, i) => {
    const at = 6 + 16 * i;
    header.writeUInt8(size >= 256 ? 0 : size, at);
    header.writeUInt8(size >= 256 ? 0 : size, at + 1);
    header.writeUInt8(0, at + 2);
    header.writeUInt8(0, at + 3);
    header.writeUInt16LE(1, at + 4);
    header.writeUInt16LE(32, at + 6);
    header.writeUInt32LE(data.length, at + 8);
    header.writeUInt32LE(offset, at + 12);
    offset += data.length;
  });
  return Buffer.concat([header, ...images.map((i) => i.data)]);
}

mkdirSync(OUT, { recursive: true });
// Small sizes: a slightly larger creature, so the shape still reads at 16 px.
const small = square(32, 0.92, 7);
writeFileSync(join(OUT, "favicon.svg"), `${small}\n`);
const sizes = [16, 32, 48].map((size) => ({ size, data: png(small, size) }));
writeFileSync(join(OUT, "favicon.ico"), ico(sizes));
writeFileSync(join(OUT, "icon-32.png"), sizes[1].data);
writeFileSync(join(OUT, "apple-touch-icon.png"), png(square(180, 0.72, 0), 180));
writeFileSync(join(OUT, "icon-192.png"), png(square(192, 0.72, 0), 192));
writeFileSync(join(OUT, "icon-512.png"), png(square(512, 0.72, 0), 512));

// Social image: the logo, the headline and the formats, on the brand surface.
const logoWidth = 560;
const logoScale = logoWidth / LOGO_W;
const og = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1200 630" width="1200" height="630">
<rect width="1200" height="630" fill="${SURFACE}"/>
<g transform="translate(96 150) scale(${logoScale.toFixed(5)})">${logo}</g>
<text x="96" y="${150 + LOGO_H * logoScale + 118}" font-family="Inter" font-weight="600" font-size="68" letter-spacing="-2" fill="#E5E5E5">Loud music, no effort.</text>
<text x="96" y="${150 + LOGO_H * logoScale + 178}" font-family="Inter" font-size="30" fill="#ADADAD">Free true-peak limiter · VST3 · CLAP · VirtualDJ · Windows</text>
</svg>`;
writeFileSync(join(SITE, "assets", "og.png"), png(og, 1200));
console.log("icons: favicon.svg, favicon.ico, icon-32/192/512.png, apple-touch-icon.png, og.png");
