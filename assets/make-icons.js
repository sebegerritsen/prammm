// Draws the Prammm logo (a postage stamp with "17") and the tray icons into the folder given.
// Needs Node with Playwright's Chromium and the Bitstream Charter font:
//   node assets/make-icons.js assets
const { chromium } = require('playwright');
const fs = require('fs');
const path = require('path');
const out = process.argv[2] || '.';

const CREAM = '#F4EEDC';
const GREEN = '#2F5D50';
const RED = '#E4572E';

// Holes punched along the edge of a w x h stamp at (x0, y0).
function perforation(x0, y0, w, h, r, step) {
  let s = '';
  for (let x = x0; x <= x0 + w + 0.1; x += step) s += `<circle cx="${x}" cy="${y0}" r="${r}"/><circle cx="${x}" cy="${y0 + h}" r="${r}"/>`;
  for (let y = y0; y <= y0 + h + 0.1; y += step) s += `<circle cx="${x0}" cy="${y}" r="${r}"/><circle cx="${x0 + w}" cy="${y}" r="${r}"/>`;
  return s;
}

// The full logo: sound wave, recording dot, "17" as the stamp's value and the name.
const logo = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="66 36 380 440" width="380" height="440">
 <defs><mask id="m"><rect width="512" height="512" fill="#fff"/><g fill="#000">${perforation(66, 36, 380, 440, 11, 31.6)}</g></mask></defs>
 <rect x="66" y="36" width="380" height="440" fill="${CREAM}" mask="url(#m)"/>
 <rect x="96" y="66" width="320" height="380" fill="${GREEN}"/>
 <path d="M126 300 h30 l12 -40 l16 80 l16 -110 l16 120 l14 -70 l12 20 h30" fill="none" stroke="${CREAM}" stroke-width="6" stroke-linecap="round" stroke-linejoin="round" opacity=".9"/>
 <text x="396" y="168" text-anchor="end" font-family="Bitstream Charter" font-weight="700" font-size="120" fill="${CREAM}">17</text>
 <text x="256" y="420" text-anchor="middle" font-family="Bitstream Charter" font-weight="700" font-size="34" letter-spacing="10" fill="${CREAM}">PRAMMM</text>
 <circle cx="372" cy="300" r="14" fill="${RED}"/>
</svg>`;

// Square, for app icons: the stamp centred on a transparent square.
const square = (svg) => `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" width="512" height="512">
 <g transform="translate(256 256) scale(1.12) translate(-256 -256)">${svg.replace(/<svg[^>]*>|<\/svg>/g, '')}</g></svg>`;

// Small sizes (tray, 16-32 px icons): only a big "17" on the stamp, in the given colour.
const small = (fill) => `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64" width="64" height="64">
 <defs><mask id="s"><rect width="64" height="64" fill="#fff"/><g fill="#000">${perforation(4, 4, 56, 56, 2.6, 7)}</g></mask></defs>
 <rect x="4" y="4" width="56" height="56" fill="${CREAM}" mask="url(#s)"/>
 <rect x="9" y="9" width="46" height="46" fill="${fill}"/>
 <text x="32" y="45.5" text-anchor="middle" font-family="Bitstream Charter" font-weight="700" font-size="35" letter-spacing="-1" fill="${CREAM}">17</text>
</svg>`;

const wordmark = `<div id="w" style="display:inline-flex;align-items:center;gap:28px;padding:8px">
 <div style="width:190px;height:220px">${logo.replace('width="380" height="440"', 'width="190" height="220"')}</div>
 <span style="font:700 120px 'Bitstream Charter';color:${GREEN};letter-spacing:2px">Prammm</span></div>`;

// An .ico file holding PNG images, one per size.
function ico(pngs) {
  const head = Buffer.alloc(6 + 16 * pngs.length);
  head.writeUInt16LE(0, 0); head.writeUInt16LE(1, 2); head.writeUInt16LE(pngs.length, 4);
  let offset = head.length;
  pngs.forEach(([size, data], i) => {
    const e = 6 + 16 * i;
    head.writeUInt8(size >= 256 ? 0 : size, e); head.writeUInt8(size >= 256 ? 0 : size, e + 1);
    head.writeUInt16LE(1, e + 4); head.writeUInt16LE(32, e + 6);
    head.writeUInt32LE(data.length, e + 8); head.writeUInt32LE(offset, e + 12);
    offset += data.length;
  });
  return Buffer.concat([head, ...pngs.map(([, d]) => d)]);
}

(async () => {
  const browser = await chromium.launch();
  async function png(svg, size) {
    const page = await browser.newPage({ deviceScaleFactor: 1 });
    const sized = svg.replace(/width="\d+" height="\d+"/, `width="${size}" height="${size}"`);
    await page.setContent(`<body style="margin:0">${sized}</body>`);
    const data = await page.locator('svg').first().screenshot({ omitBackground: true });
    await page.close();
    return data;
  }
  const big = square(logo);
  fs.writeFileSync(path.join(out, 'prammm-1024.png'), await png(big, 1024));
  fs.writeFileSync(path.join(out, 'prammm-256.png'), await png(big, 256));
  const sizes = [];
  for (const s of [16, 24, 32]) sizes.push([s, await png(small(GREEN), s)]);
  for (const s of [48, 64, 128, 256]) sizes.push([s, await png(big, s)]);
  fs.writeFileSync(path.join(out, 'prammm.ico'), ico(sizes));
  // Tray: grey watching, red recording, amber paused, green transcribing or summarising.
  const tray = { idle: '#6B727B', recording: '#C8322B', paused: '#B9800A', busy: GREEN };
  for (const [name, fill] of Object.entries(tray)) fs.writeFileSync(path.join(out, `tray-${name}.png`), await png(small(fill), 32));
  const page = await browser.newPage({ deviceScaleFactor: 2 });
  await page.setContent(`<body style="margin:0">${wordmark}</body>`);
  await page.locator('#w').screenshot({ path: path.join(out, 'prammm-wordmark.png'), omitBackground: true });
  await browser.close();
})();
