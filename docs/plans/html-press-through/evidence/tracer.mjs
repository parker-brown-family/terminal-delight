// Tracer round for "press-through": a page set up the way TD's snapshot engine sets one up
// (fresh context, network blocked, TD's notes-UI-hiding sheet and error hook before the page's
// first byte), then (1) a census of what looks pressable across real briefs and (2) a real
// CDP click into a choice card, read back through the page's own notes and a re-photographed band.
import { createRequire } from 'node:module';
import { readdirSync, statSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
const require = createRequire('/home/parker/Work/omarchy-web-theme/package.json');
const { chromium } = require('playwright-core');
const exe = process.env.HOME + '/.cache/ms-playwright/chromium_headless_shell-1255/chrome-headless-shell-linux64/chrome-headless-shell';
const HIDE = `.notebar, .note-btn, .concur-zone, nav.sections[data-reader-ui] { visibility: hidden !important; }
.notable.has-note, tr.notable.has-note > td:first-child { box-shadow: none !important; }`;
const INIT = `window.BRIEF_READING_HOST = { recording: false }; window.__tdErrors = [];
window.addEventListener('error', function (e) { window.__tdErrors.push(String(e.message)); });
try { var s = new CSSStyleSheet(); s.replaceSync(${JSON.stringify(HIDE)}); document.adoptedStyleSheets = document.adoptedStyleSheets.concat([s]); } catch (e) {}`;
function briefs(dir, out = [], depth = 0) {
  if (depth > 4) return out;
  for (const n of readdirSync(dir)) {
    const p = join(dir, n); let st; try { st = statSync(p); } catch { continue; }
    if (st.isDirectory() && !n.startsWith('.') && n !== 'node_modules') briefs(p, out, depth + 1);
    else if (n.endsWith('.html') && !n.endsWith('.src.html') && st.size < 8e6) {
      const head = readFileSync(p, 'utf8'); if (head.includes('id="report-notes"')) out.push(p);
    }
  }
  return out;
}
const list = [...briefs('/home/parker/Work/reports'), ...briefs('/home/parker/Work/terminal-delight/docs/plans')];
const b = await chromium.launch({ headless: true, executablePath: exe });
async function page() {
  const ctx = await b.newContext({ viewport: { width: 968, height: 1200 }, reducedMotion: 'no-preference' });
  await ctx.route(/^(https?|wss?):/, (r) => r.abort());
  await ctx.addInitScript(INIT);
  return { ctx, p: await ctx.newPage() };
}
// (1) census
const CENSUS = () => {
  const chrome = (e) => e.closest('.notebar, .note-btn, .concur-zone, nav.sections, dialog#d-note, dialog#d-export, [data-reader-ui]');
  const all = [...document.querySelectorAll('body *')].filter((e) => {
    const r = e.getBoundingClientRect(); if (!r.width || !r.height || chrome(e)) return false;
    return getComputedStyle(e).cursor === 'pointer' || e.matches('button, summary, input, select, textarea, [onclick], [role=button], [tabindex]:not([tabindex="-1"])');
  });
  // keep outermost pressable only
  const top = all.filter((e) => !all.some((o) => o !== e && o.contains(e)));
  const kind = (e) => e.matches('a[href]') ? 'link' : e.closest('[data-dlg]') ? 'dialog button' : e.matches('.choice .option') ? 'choice card'
    : e.matches('summary, details') ? 'details toggle' : e.matches('input, select, textarea') ? 'form field' : e.matches('video, audio') ? 'media' : 'other control';
  const out = {}; top.forEach((e) => { const k = kind(e); out[k] = (out[k] || 0) + 1; });
  const samples = top.filter((e) => kind(e) === 'other control').slice(0, 3).map((e) => e.tagName.toLowerCase() + (e.className && typeof e.className === 'string' ? '.' + e.className.split(' ')[0] : ''));
  return { out, samples };
};
const total = {}, withOther = [], sample = {};
let n = 0;
for (const f of list) {
  const { ctx, p } = await page();
  try { await p.goto('file://' + f, { waitUntil: 'load', timeout: 8000 }); await p.waitForTimeout(150);
    const { out, samples } = await p.evaluate(CENSUS); n++;
    for (const [k, v] of Object.entries(out)) total[k] = (total[k] || 0) + v;
    if (out['other control'] || out['details toggle'] || out['form field']) withOther.push(f.replace('/home/parker/Work/', ''));
    samples.forEach((s) => { sample[s] = (sample[s] || 0) + 1; });
  } catch (e) {} finally { await ctx.close(); }
}
console.log(JSON.stringify({ briefs: n, pressable: total, briefsWithUnpressable: withOther.length, commonOther: Object.entries(sample).sort((a, b) => b[1] - a[1]).slice(0, 8) }, null, 1));
// (2) the seam: a real CDP click into a choice card
const { ctx, p } = await page();
await p.goto('file:///home/parker/Work/reports/briefing-choices/2026-12-10-one-glitch.html', { waitUntil: 'load' });
await p.evaluate(() => document.querySelectorAll('[data-fx-demo]').forEach((c) => c.removeAttribute('data-fx-demo')));
const cdp = await ctx.newCDPSession(p);
const card = p.locator('#q-demo-line .option:not(.fx-ghost)').nth(1);
await card.scrollIntoViewIfNeeded();
const bb = await card.boundingBox();
const before = await p.evaluate(() => JSON.stringify(window.BriefNotes.snapshot().notes));
await p.evaluate(() => { window.__muts = 0; new MutationObserver((m) => { window.__muts += m.length; }).observe(document.body, { subtree: true, attributes: true, childList: true }); });
const t0 = performance.now();
for (const type of ['mousePressed', 'mouseReleased']) await cdp.send('Input.dispatchMouseEvent', { type, x: bb.x + bb.width / 2, y: bb.y + bb.height / 2, button: 'left', clickCount: 1 });
const tClick = performance.now() - t0;
const after = await p.evaluate(() => ({ notes: JSON.stringify(window.BriefNotes.snapshot().notes), muts: window.__muts, picked: document.querySelector('#q-demo-line .option.picked h4')?.textContent, errors: window.__tdErrors }));
const t1 = performance.now();
const shot = await cdp.send('Page.captureScreenshot', { format: 'png', clip: { x: bb.x, y: bb.y + (await p.evaluate(() => scrollY)), width: bb.width, height: bb.height, scale: 1.6 } , captureBeyondViewport: true });
const tShot = performance.now() - t1;
const { writeFileSync } = await import('node:fs'); writeFileSync('seam-card.png', Buffer.from(shot.data, 'base64'));
// motion: how fast can one card be re-photographed while it glitches?
const t2 = performance.now(); let frames = 0;
while (performance.now() - t2 < 1000) { await cdp.send('Page.captureScreenshot', { format: 'jpeg', quality: 80, clip: { x: bb.x, y: bb.y + (await p.evaluate(() => scrollY)), width: bb.width, height: bb.height, scale: 1.6 }, captureBeyondViewport: true }); frames++; }
console.log(JSON.stringify({ seam: { notesChanged: before !== after.notes, pickedNow: after.picked, mutations: after.muts, pageErrors: after.errors, clickMs: Math.round(tClick), bandShotMs: Math.round(tShot), cardFramesPerSecond: frames, notes: after.notes.slice(0, 160) } }, null, 1));
await b.close();
