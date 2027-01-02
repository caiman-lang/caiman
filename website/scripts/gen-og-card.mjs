// Writes public/og-card.png, the one social preview image of the portal.
//
// The card is drawn here instead of being rendered from text: the portal ships no font and no image
// library, so the card is a geometric mark. Regenerate with `node scripts/gen-og-card.mjs`; the output is
// deterministic (same bytes for the same source).
import { deflateSync } from 'node:zlib';
import { writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';

const WIDTH = 1200;
const HEIGHT = 630;

const crcTable = (() => {
  const table = new Uint32Array(256);
  for (let n = 0; n < 256; n += 1) {
    let c = n;
    for (let k = 0; k < 8; k += 1) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    table[n] = c >>> 0;
  }
  return table;
})();

function crc32(bytes) {
  let c = 0xffffffff;
  for (const byte of bytes) c = crcTable[(c ^ byte) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}

function chunk(type, data) {
  const length = Buffer.alloc(4);
  length.writeUInt32BE(data.length, 0);
  const body = Buffer.concat([Buffer.from(type, 'ascii'), data]);
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(body), 0);
  return Buffer.concat([length, body, crc]);
}

function pixel(x, y) {
  const u = x / WIDTH;
  const v = y / HEIGHT;
  // Background: a vertical gradient in the portal's teal.
  let r = Math.round(11 + 18 * v);
  let g = Math.round(52 + 44 * v);
  let b = Math.round(52 + 40 * v);
  // Three river bands.
  for (let band = 0; band < 3; band += 1) {
    const centre = 0.42 + band * 0.16;
    const wave = Math.sin(u * Math.PI * 3 + band * 1.3) * 0.035;
    const distance = Math.abs(v - centre - wave);
    if (distance < 0.022) {
      r = 127;
      g = 209;
      b = 199;
    } else if (distance < 0.03) {
      r = Math.round((r + 127) / 2);
      g = Math.round((g + 209) / 2);
      b = Math.round((b + 199) / 2);
    }
  }
  // A disc in the upper left.
  const dx = (u - 0.16) * WIDTH;
  const dy = (v - 0.2) * HEIGHT;
  if (dx * dx + dy * dy < 52 * 52) {
    r = 127;
    g = 209;
    b = 199;
  }
  return [r, g, b];
}

const raw = Buffer.alloc((WIDTH * 3 + 1) * HEIGHT);
let offset = 0;
for (let y = 0; y < HEIGHT; y += 1) {
  raw[offset] = 0; // filter: none
  offset += 1;
  for (let x = 0; x < WIDTH; x += 1) {
    const [r, g, b] = pixel(x, y);
    raw[offset] = r;
    raw[offset + 1] = g;
    raw[offset + 2] = b;
    offset += 3;
  }
}

const ihdr = Buffer.alloc(13);
ihdr.writeUInt32BE(WIDTH, 0);
ihdr.writeUInt32BE(HEIGHT, 4);
ihdr[8] = 8; // bit depth
ihdr[9] = 2; // colour type: truecolour
ihdr[10] = 0;
ihdr[11] = 0;
ihdr[12] = 0;

const png = Buffer.concat([
  Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
  chunk('IHDR', ihdr),
  chunk('IDAT', deflateSync(raw, { level: 9 })),
  chunk('IEND', Buffer.alloc(0)),
]);

const out = fileURLToPath(new URL('../public/og-card.png', import.meta.url));
writeFileSync(out, png);
console.log(`gen-og-card: wrote ${path.relative(process.cwd(), out)} (${png.length} bytes)`);
