import { createRequire } from 'node:module';
const require = createRequire('/home/parker/Work/omarchy-web-theme/package.json');
const { chromium } = require('playwright-core');
const exe = process.env.HOME + '/.cache/ms-playwright/chromium_headless_shell-1255/chrome-headless-shell-linux64/chrome-headless-shell';
const b = await chromium.launch({ headless: true, executablePath: exe });
const ctx = await b.newContext({ viewport: { width: 968, height: 1200 }, deviceScaleFactor: 1.6 });
const p = await ctx.newPage();
await p.goto('file:///home/parker/Work/reports/briefing-choices/2026-12-10-one-glitch.html', { waitUntil: 'load' });
const cdp = await ctx.newCDPSession(p);
const card = p.locator('#q-demo-line .option:not(.fx-ghost)').nth(0);
await card.scrollIntoViewIfNeeded(); const bb = await card.boundingBox();
const clip = { x: bb.x, y: bb.y, width: bb.width, height: bb.height, scale: 1 };
const out = {};
for (const [name, opts] of [['png in view', { format: 'png', clip }], ['jpeg in view', { format: 'jpeg', quality: 80, clip }], ['jpeg, no surface flush', { format: 'jpeg', quality: 80, clip, optimizeForSpeed: true }]]) {
  await cdp.send('Page.captureScreenshot', opts);
  const t = performance.now(); let n = 0; while (performance.now() - t < 1500) { await cdp.send('Page.captureScreenshot', opts); n++; }
  out[name] = +(n / 1.5).toFixed(1) + ' fps';
}
// screencast: frames the compositor pushes while the card glitches
let frames = 0; cdp.on('Page.screencastFrame', async (f) => { frames++; await cdp.send('Page.screencastFrameAck', { sessionId: f.sessionId }); });
await cdp.send('Page.startScreencast', { format: 'jpeg', quality: 80, everyNthFrame: 1 });
const t = performance.now(); await card.click(); await p.waitForTimeout(1500); await cdp.send('Page.stopScreencast');
out['screencast during a glitch'] = +(frames / ((performance.now() - t) / 1000)).toFixed(1) + ' fps (whole viewport)';
console.log(JSON.stringify(out, null, 1)); await b.close();
