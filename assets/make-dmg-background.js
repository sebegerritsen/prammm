// Draws the background of the Mac disk image's window into the folder given, at 1x and 2x.
// Needs Node with Playwright's Chromium:
//   node assets/make-dmg-background.js installer/macos
// Finder puts the two icons on top; their places are in installer/macos/dmg-settings.py.
// Finder writes the icon names in black over a background picture, so keep that part light.
const { chromium } = require('playwright');
const fs = require('fs');
const path = require('path');
const out = process.argv[2] || '.';

const PAGE = '#E1EDE4';
const GREEN = '#2B5C4E';
const CREAM = '#F8F3E3';
const SOFT = '#47594F';
const RED = '#E4572E';

// The window shows 660 x 440; the green runs on below it in case Finder shows a little more.
const W = 660;
const H = 480;
const STRIP = 334;

const font = (weight, name) => {
  const data = fs.readFileSync(path.join(__dirname, 'fonts', `SchibstedGrotesk-${name}.ttf`)).toString('base64');
  return `@font-face{font-family:Schibsted;font-weight:${weight};src:url(data:font/ttf;base64,${data})}`;
};

// The strip's top edge is perforated like the stamp.
let holes = '';
for (let x = 0; x <= W; x += 15) holes += `<circle cx="${x}" cy="${STRIP}" r="5"/>`;

const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="${W}" height="${H}" viewBox="0 0 ${W} ${H}" font-family="Schibsted">
 <rect width="${W}" height="${H}" fill="${PAGE}"/>
 <text x="330" y="56" text-anchor="middle" font-weight="700" font-size="27" fill="${GREEN}">Sleep Prammm 17 naar Applications</text>
 <text x="330" y="83" text-anchor="middle" font-weight="500" font-size="15" fill="${SOFT}">Drag Prammm 17 to Applications</text>
 <g fill="none" stroke="${GREEN}" stroke-width="5" stroke-linecap="round" stroke-linejoin="round">
  <path d="M266 200 h16 l8 -22 l10 44 l11 -62 l11 68 l9 -40 l7 12 h54"/>
  <path d="M379 187 l13 13 l-13 13"/>
 </g>
 <circle cx="250" cy="200" r="6.5" fill="${RED}"/>
 <rect y="${STRIP}" width="${W}" height="${H - STRIP}" fill="${GREEN}"/>
 <g fill="${PAGE}">${holes}</g>
 <g fill="${CREAM}" font-size="13.5">
  <g transform="translate(40 0)">
   <text y="370" font-weight="700" font-size="15">De eerste keer geblokkeerd?</text>
   <text y="392">Ga naar Systeeminstellingen &gt;</text>
   <text y="411">Privacy en beveiliging: <tspan font-weight="700">Open toch</tspan></text>
  </g>
  <g transform="translate(362 0)">
   <text y="370" font-weight="700" font-size="15">Blocked the first time?</text>
   <text y="392">Go to System Settings &gt;</text>
   <text y="411">Privacy &amp; Security: <tspan font-weight="700">Open Anyway</tspan></text>
  </g>
 </g>
</svg>`;

(async () => {
  const browser = await chromium.launch();
  for (const [scale, name] of [[1, 'dmg-background.png'], [2, 'dmg-background@2x.png']]) {
    const page = await browser.newPage({ viewport: { width: W, height: H }, deviceScaleFactor: scale });
    await page.setContent(`<style>${font(500, 'Medium')}${font(700, 'Bold')}body{margin:0}svg{display:block;font-weight:500}</style>${svg}`);
    await page.evaluate(() => document.fonts.ready);
    await page.screenshot({ path: path.join(out, name) });
    await page.close();
  }
  await browser.close();
})();
