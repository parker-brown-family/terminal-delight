// Slice tracer: the page-side half (extract.js arm/settle/rest) driven over the
// same CDP calls the snapshot engine makes, at the reader's geometry.
import { createRequire } from 'node:module';
import { readFileSync, writeFileSync } from 'node:fs';
const require = createRequire('/home/parker/Work/omarchy-web-theme/package.json');
const { chromium } = require('playwright-core');
const exe = process.env.HOME + '/.cache/ms-playwright/chromium_headless_shell-1255/chrome-headless-shell-linux64/chrome-headless-shell';
const EXTRACT = readFileSync(new URL('../../../../app/src/docview/extract.js', import.meta.url), 'utf8');
const OUT = process.env.OUT || '.';
const b = await chromium.launch({ headless: true, executablePath: exe });
async function open(file) {
  const ctx = await b.newContext({ viewport: { width: 968, height: 900 }, deviceScaleFactor: 1.6, reducedMotion: 'reduce' });
  await ctx.route(/^(https?|wss?):/, (r) => r.abort());
  const p = await ctx.newPage(); const cdp = await ctx.newCDPSession(p);
  await p.goto('file://' + file, { waitUntil: 'load' });
  await cdp.send('Runtime.evaluate', { expression: `document.fonts.ready.then(() => {${EXTRACT}})`, awaitPromise: true });
  return { ctx, p, cdp };
}
const ev = async (cdp, expression) => { const r = await cdp.send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true }); if (r.exceptionDetails) throw new Error(JSON.stringify(r.exceptionDetails)); return r.result.value; };
async function input(cdp, kind, x, docY, least) {
  const t0 = performance.now();
  const sy = await ev(cdp, `window.__terminalDelight.arm(${docY})`);
  const y = docY - sy;
  if (kind === 'press') for (const type of ['mousePressed', 'mouseReleased']) await cdp.send('Input.dispatchMouseEvent', { type, x, y, button: 'left', clickCount: 1 });
  else await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y });
  const got = await ev(cdp, `window.__terminalDelight.settle(${least}, 60, 900)`);
  return { ...got, ms: Math.round(performance.now() - t0) };
}
const out = {};
// 1. hover a name mark deep in a page: the card opens, the area holds it, a clip photographs it
{
  const { ctx, p, cdp } = await open('/home/parker/Work/reports/halo/2026-12-09-halo-takeover-plan.html');
  const marks = await p.evaluate(() => [...document.querySelectorAll('.nm')].map((e) => { const r = e.getBoundingClientRect(); return { x: r.x + r.width / 2, y: r.y + scrollY + r.height / 2, t: e.textContent }; }));
  const m = marks.find((k) => k.y > 2500) || marks[marks.length - 1];
  const h = await input(cdp, 'hover', m.x, m.y, 380);
  const tipShown = await p.evaluate(() => { const t = document.getElementById('tip'); return !!t && t.classList.contains('tip-on'); });
  // clip semantics: page coordinates while the page is scrolled
  const shot = await cdp.send('Page.captureScreenshot', { format: 'png', clip: { ...h.area, width: h.area.w, height: h.area.h, scale: 1 }, captureBeyondViewport: false, fromSurface: true });
  writeFileSync(OUT + '/seam2-hover-patch.png', Buffer.from(shot.data, 'base64'));
  // leave: pointer off the page
  await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: -1, y: -1 });
  const after = await ev(cdp, `new Promise(r => requestAnimationFrame(() => r({ hovered: document.querySelectorAll(':hover').length, tip: !!document.querySelector('#tip.tip-on') })))`);
  await ev(cdp, 'window.__terminalDelight.rest()');
  out.hover = { mark: m.t, markY: Math.round(m.y), ms: h.ms, scrollY: h.scroll_y, area: h.area, mutated: h.mutated, tipShown, afterLeave: after };
  await ctx.close();
}
// 2. press a <details> summary: the page changes height, settle sees it
{
  const f = '/home/parker/Work/reports/2026-10-17-terminal-state.html';
  const { ctx, p, cdp } = await open(f);
  const s = await p.evaluate(() => { const e = [...document.querySelectorAll('details:not([open]) > summary')][0]; if (!e) return null; const r = e.getBoundingClientRect(); return { x: r.x + 10, y: r.y + scrollY + r.height / 2, h: document.documentElement.scrollHeight }; });
  if (s) { const g = await input(cdp, 'press', s.x, s.y, 0); await ev(cdp, 'window.__terminalDelight.rest()');
    out.details = { ms: g.ms, mutated: g.mutated, heightBefore: s.h, heightAfter: g.height, openNow: await p.evaluate(() => document.querySelectorAll('details[open]').length) }; }
  await ctx.close();
}
// 3. a press on plain text changes nothing; a confirm() from a press does not block
{
  const { ctx, p, cdp } = await open('/home/parker/Work/reports/halo/2026-12-09-halo-takeover-plan.html');
  const g = await input(cdp, 'press', 300, 400, 0);
  await p.evaluate(() => { const b = document.createElement('button'); b.id = 'cf'; b.textContent = 'ask'; b.style.cssText = 'position:absolute;left:10px;top:10px;z-index:99999'; b.onclick = () => { b.dataset.answer = String(confirm('sure?')); }; document.body.appendChild(b); });
  const c = await input(cdp, 'press', 20, 20, 0);
  out.plain = { mutated: g.mutated, ms: g.ms }; out.confirm = { answered: await p.evaluate(() => document.getElementById('cf').dataset.answer), ms: c.ms };
  await ctx.close();
}
console.log(JSON.stringify(out, null, 1)); await b.close();
