// Regenerates docs/hero.gif: `bun add playwright-core && bun render.mjs 120`, then
// ffmpeg -framerate 30 -i frames/%03d.png -vf "scale=1100:-1:flags=lanczos,split[a][b];[a]palettegen=max_colors=128[p];[b][p]paletteuse=dither=sierra2_4a:diff_mode=rectangle" -loop 0 ../hero.gif
// Renders hero.html into frames/NNN.png, token moving left to right; last frame = at the right end.
import { chromium } from "playwright-core";
import { mkdirSync } from "node:fs";
import { pathToFileURL } from "node:url";
import { join } from "node:path";

const here = import.meta.dir;
const N = Number(process.argv[2] ?? 120);
const exe = join(process.env.LOCALAPPDATA, "ms-playwright/chromium-1254/chrome-win64/chrome.exe");
mkdirSync(join(here, "frames"), { recursive: true });
const browser = await chromium.launch({ executablePath: exe });
const page = await browser.newPage({ viewport: { width: 1100, height: 400 }, deviceScaleFactor: 2 });
await page.goto(pathToFileURL(join(here, "hero.html")).href);
await page.evaluate(() => document.fonts.ready);
await page.waitForTimeout(300);
for (let i = 0; i < N; i++) {
	await page.evaluate((t) => window.setT(t), i / (N - 1));
	await page.screenshot({ path: join(here, "frames", String(i).padStart(3, "0") + ".png") });
}
await browser.close();
console.log(`${N} frames`);
