#!/usr/bin/env node
/* ==========================================================================
   Verifies the kiosk family against a running site.

     node scripts/verify-kiosks.mjs http://127.0.0.1:8791
     node scripts/verify-kiosks.mjs https://terminal-delight.brownfamilysports.com

   This exists because the previous verification harness lived in a session
   scratchpad, was recommended for the repo in the theme-spine handoff, and
   then was deleted along with the scratchpad — so the next person had nothing
   to run. It asserts on computed style and on the console, not on a
   screenshot, because the thing that kept going wrong on this site was
   invisible in screenshots: a 404 on every page load.

   It takes Playwright from wherever it is already installed on this box and
   drives the system chromium, so it downloads nothing.
   ========================================================================== */

import { createRequire } from 'node:module';
import { existsSync } from 'node:fs';

const BASE = (process.argv[2] || 'http://127.0.0.1:8791').replace(/\/$/, '');

const PW_CANDIDATES = [
  '/home/parker/BROWN-FAMILY-SPORTS/Software/wellness-with-kate-site/node_modules/playwright/index.js',
  '/home/parker/ai-garrison/node_modules/playwright/index.js',
];
const pwPath = PW_CANDIDATES.find(existsSync);
if (!pwPath) {
  console.error('No playwright install found. Looked in:\n  ' + PW_CANDIDATES.join('\n  '));
  process.exit(2);
}
const { chromium } = await createRequire(import.meta.url)(pwPath);

/* id, path, and whether the theme is expected to reach :root. The cabinets
   are painted on the strip only — see assets/kiosk-chrome.js.

   info.html left the family on 2026-09-24. It now wears the vanilla
   Terminal Delight shell (assets/td-shell.*) that the docs site shares, with
   its own glass/paper modes, so it carries no strip and takes no Omarchy
   palette. The strip on the other pages still links to it. */
const KIOSKS = [
  { id: 'omarchy', path: '/omarchy.html',     root: true  },
  { id: 'agents',  path: '/agents.html',      root: true  },
  { id: 'tv',      path: '/tv.html',          root: false },
  { id: 'global',  path: '/global.html',      root: false },
  { id: 'crawl',   path: '/start-crawl.html', root: false },
];

/* Parker runs tiled panes. 968x1790 and 390x844 are real widths on this
   machine, not hypothetical ones, and a gate above them has shipped a
   feature that did not exist for him before. */
const VIEWPORTS = [
  { w: 1800, h: 1000 }, { w: 1440, h: 900 }, { w: 968, h: 1790 },
  { w: 900,  h: 900  }, { w: 760,  h: 900 }, { w: 390, h: 844  },
];

let pass = 0, fail = 0;
const failures = [];
function check(name, ok, detail) {
  if (ok) { pass++; }
  else { fail++; failures.push(`${name}${detail ? ' — ' + detail : ''}`); }
}

const browser = await chromium.launch({ executablePath: '/usr/bin/chromium' });
const ctx = await browser.newContext();

/* ---- 1. the favicon, which is the whole of #254 ------------------------ */
{
  const page = await ctx.newPage();
  const r = await page.goto(BASE + '/favicon.ico');
  check('favicon.ico serves 200', r && r.status() === 200, r ? `got ${r.status()}` : 'no response');
  const s = await page.goto(BASE + '/favicon.svg');
  check('favicon.svg serves 200', s && s.status() === 200, s ? `got ${s.status()}` : 'no response');
  await page.close();
}

/* ---- 2. every kiosk: clean console, head parity, strip present --------- */
for (const k of KIOSKS) {
  const page = await ctx.newPage();
  const errors = [];
  page.on('console', (m) => { if (m.type() === 'error') errors.push(m.text()); });
  page.on('pageerror', (e) => errors.push('pageerror: ' + e.message));
  page.on('requestfailed', (rq) => { if (rq.url().startsWith(BASE)) errors.push('requestfailed: ' + rq.url()); });

  await page.goto(BASE + k.path, { waitUntil: 'domcontentloaded' });
  await page.waitForTimeout(350);   // let the strip mount and the wall paint

  check(`${k.id}: no console errors`, errors.length === 0, errors.slice(0, 3).join(' | '));

  const head = await page.evaluate(() => ({
    icons: document.querySelectorAll('link[rel="icon"]').length,
    og: document.querySelectorAll('meta[property^="og:"]').length,
    csp: !!document.querySelector('meta[http-equiv="Content-Security-Policy"]'),
    title: document.title,
  }));
  check(`${k.id}: declares an icon`, head.icons >= 1, `${head.icons} found`);
  check(`${k.id}: has social tags`, head.og >= 4, `${head.og} og tags`);
  check(`${k.id}: has a CSP`, head.csp);

  /* The family strip was removed on 2026-09-24: on the Omarchy kiosk it
     stacked a second top bar over the page's own navigation. It must not
     come back. Every kiosk still needs a way back to the info page — as a
     link, or, on the cabinets, as a button drawn on the CRT whose target
     sits in a script table (`url:'info.html'`) rather than in an <a>. */
  const out = await page.evaluate(() => ({
    strip: !!document.querySelector('.kiosk-strip'),
    anchor: [...document.querySelectorAll('a[href]')].some((a) => /(^|\/)(info|index)(\.html)?([#?].*)?$/.test(a.getAttribute('href'))),
    drawn: /url\s*:\s*['"](\/?info(\.html)?|\/)([#?][^'"]*)?['"]/.test(document.documentElement.innerHTML),
  }));
  check(`${k.id}: no family strip`, !out.strip);
  check(`${k.id}: has a way back to info`, out.anchor || out.drawn, `anchor=${out.anchor} drawn=${out.drawn}`);
  await page.close();
}

/* ---- 3. the pick travels, and lands where it should -------------------- */
{
  const page = await ctx.newPage();
  await page.goto(BASE + '/agents.html', { waitUntil: 'domcontentloaded' });
  await page.waitForTimeout(350);

  /* Probe the role variable AND a real element's rendered colour. The obvious
     probe — body's backgroundColor — is useless here and quietly so: the page
     paints itself with a radial-gradient, so background-color is transparent
     before and after, and an assertion on it reads "no repaint" on a page that
     is repainting perfectly. */
  const snap = () => page.evaluate(() => ({
    bg: getComputedStyle(document.documentElement).getPropertyValue('--bg').trim(),
    ink: getComputedStyle(document.querySelector('p, a, li') || document.body).color,
  }));
  const before = await snap();
  /* The agent wall's own picker lived in the family strip and went with it,
     so the pick is stored the way the Omarchy kiosk's picker stores it, and
     the wall is reloaded to wear it. */
  await page.evaluate(() => localStorage.setItem('td-kiosk-theme', 'tokyo-night'));
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForTimeout(350);
  const after = await snap();
  check('agents wears a stored pick',
    after.bg === '#1a1b26' && before.ink !== after.ink,
    `--bg ${before.bg} -> ${after.bg}; ink ${before.ink} -> ${after.ink}`);

  /* Same storage, different page: this is the thing that did not exist
     before — a theme chosen on one kiosk being worn by the next. */
  await page.goto(BASE + '/omarchy.html', { waitUntil: 'domcontentloaded' });
  /* the Omarchy page wears the docs' shell, where data-theme is glass or paper
     and the theme's own name is data-palette */
  const carried2 = await page.evaluate(() => document.documentElement.getAttribute('data-palette'));
  check('the pick travels to omarchy', carried2 === 'tokyo-night', `data-palette=${carried2}`);

  /* And the cabinets do NOT get repainted: the TV keeps its own brass. A root
     paint would have silently replaced it with the palette's. */
  await page.goto(BASE + '/tv.html', { waitUntil: 'domcontentloaded' });
  const cabinet = await page.evaluate(() => ({
    brass: getComputedStyle(document.documentElement).getPropertyValue('--brass').trim(),
  }));
  check('TV keeps its own --brass', cabinet.brass === '#caa84e', `--brass=${cabinet.brass}`);

  await page.evaluate(() => localStorage.clear());
  await page.close();
}

/* ---- 4. the wall's vitals ---------------------------------------------- */
{
  const page = await ctx.newPage();
  await page.goto(BASE + '/agents.html', { waitUntil: 'domcontentloaded' });
  const wall = await page.evaluate(() => {
    const cards = [...document.querySelectorAll('.card')];
    const rows = [...document.querySelectorAll('.vrow')];
    const bad = cards.filter((c) => {
      const call = c.querySelector('.call');
      if (!call) return false;
      /* The rule from #275: a bar cannot look calm while the chip says act. */
      const acting = ['STOP', 'HAND OFF', 'COMPACT'].includes(call.textContent.trim());
      const coloured = [...c.querySelectorAll('.vrow')].some((r) => r.classList.contains('t-warn') || r.classList.contains('t-bad'));
      return acting && !coloured;
    });
    return {
      cards: cards.length,
      bars: rows.length,
      calls: [...document.querySelectorAll('.call')].map((e) => e.textContent.trim()),
      labels: [...new Set([...document.querySelectorAll('.vlab')].map((e) => e.textContent))],
      disagreeing: bad.length,
      codexBlank: document.querySelectorAll('.vitals.none').length,
    };
  });
  check('wall renders cards', wall.cards > 0, `${wall.cards} cards`);
  check('vitals bars render', wall.bars >= 30, `${wall.bars} bars`);
  check('the three bars are the right three',
    ['CTX WINDOW', 'FATIGUE', 'RELEVANCE'].every((l) => wall.labels.includes(l)), wall.labels.join('/'));
  check('no card acts while every bar reads calm', wall.disagreeing === 0, `${wall.disagreeing} disagree`);
  check('the wall shows more than one verdict', new Set(wall.calls).size >= 3, wall.calls.join(','));
  check('codex panes draw no bars', wall.codexBlank > 0, `${wall.codexBlank} blank`);
  await page.close();
}

/* ---- 4b. the robot at work --------------------------------------------- */
{
  const page = await ctx.newPage();
  const failed = [];
  page.on('requestfailed', (rq) => { if (rq.url().startsWith(BASE)) failed.push(rq.url()); });
  const bad = [];
  page.on('response', (r) => { if (r.url().includes('/assets/robots/') && r.status() >= 400) bad.push(`${r.status()} ${r.url()}`); });

  await page.goto(BASE + '/agents.html', { waitUntil: 'domcontentloaded' });
  await page.waitForTimeout(1200);

  const wall = await page.evaluate(() => {
    const cards = [...document.querySelectorAll('.card')];
    const working = cards.filter((c) => c.classList.contains('working'));
    const resting = cards.filter((c) => !c.classList.contains('working') && !c.classList.contains('shell'));
    return {
      table: !!window.TD_FACES && Object.keys(window.TD_FACES.tools || {}).length,
      working: working.length,
      workingWithRobot: working.filter((c) => c.querySelector('.art.robot img.scene')).length,
      /* Precedence: a busy card wears the tool, a resting one wears the place. */
      restingWithRobot: resting.filter((c) => c.querySelector('.art.robot')).length,
      scenesLoaded: [...document.querySelectorAll('.art.robot img.scene')]
        .filter((i) => i.complete && i.naturalWidth > 0).length,
      /* The glass and the sentence are the same string, by construction. If
         these ever diverge the picture is describing one activity and the text
         another, which is the exact failure this design exists to prevent. */
      disagree: working.filter((c) => {
        const v = c.querySelector('.art .verb');
        const g = c.querySelector('.recap .ger');
        if (!v || !g) return false;
        return g.textContent.trim().toLowerCase().replace(/…$/, '') !== v.textContent.trim().toLowerCase();
      }).length,
      verbs: [...new Set([...document.querySelectorAll('.art .verb')].map((e) => e.textContent))],
    };
  });

  check('the tool-face table loads', wall.table >= 40, `${wall.table} rows`);
  check('every working card wears a robot',
    wall.working > 0 && wall.workingWithRobot === wall.working,
    `${wall.workingWithRobot}/${wall.working}`);
  check('resting cards keep their project art', wall.restingWithRobot === 0,
    `${wall.restingWithRobot} resting cards wear a tool`);
  check('every scene actually decoded', wall.scenesLoaded === wall.workingWithRobot,
    `${wall.scenesLoaded}/${wall.workingWithRobot} loaded`);
  check('the glass and the recap say the same thing', wall.disagree === 0, `${wall.disagree} disagree`);
  check('no robot asset 404s', bad.length === 0 && failed.length === 0,
    [...bad, ...failed].slice(0, 2).join(' | '));

  /* Reduced motion: an animated WebP cannot be paused, so the honest answer is
     the still prop. Assert the swap rather than trusting the media query. */
  await page.close();
  const calm = await ctx.browser().newContext({ reducedMotion: 'reduce' });
  const p2 = await calm.newPage();
  await p2.goto(BASE + '/agents.html', { waitUntil: 'domcontentloaded' });
  await p2.waitForTimeout(1200);
  const rm = await p2.evaluate(() => {
    const s = document.querySelector('.art.robot img.scene');
    const st = document.querySelector('.art.robot img.still');
    if (!s || !st) return null;
    return { scene: getComputedStyle(s).display, still: getComputedStyle(st).display };
  });
  check('reduced motion swaps the animation for the still prop',
    rm && rm.scene === 'none' && rm.still === 'block', JSON.stringify(rm));
  await calm.close();
}

/* ---- 4c. a press on the wall outlives its redraw, once a second -------- */
{
  const page = await ctx.newPage();
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto(BASE + '/agents.html', { waitUntil: 'domcontentloaded' });
  const at = await page.evaluate(() => { const r = document.querySelector('.card').getBoundingClientRect(); return { x: r.x + r.width / 2, y: r.y + 20 }; });
  await page.mouse.move(at.x, at.y);
  await page.mouse.down();
  await page.waitForTimeout(1300);   // longer than a redraw is ever away
  await page.mouse.up();
  check('a press held across a redraw still opens the card',
    await page.evaluate(() => document.getElementById('modal').classList.contains('open')));
  await page.waitForTimeout(1300);
  check('and the wall goes on moving afterwards', await page.evaluate(() => typeof pressing !== 'undefined' && !pressing && !owed));
  await page.close();
}

/* ---- 4d. reduced motion keeps the theme and the picker, and nothing drifts --
   The picker that flew into a dock beside the page is gone: the header's theme
   button is on the screen all the way down, so it is what is looked for. */
{
  const calm = await browser.newContext({ reducedMotion: 'reduce', viewport: { width: 1440, height: 900 } });
  const page = await calm.newPage();
  await page.goto(BASE + '/omarchy.html', { waitUntil: 'domcontentloaded' });
  await page.waitForTimeout(350);
  const worn = () => page.evaluate(() => ({
    theme: document.documentElement.getAttribute('data-palette'),
    picker: (() => { const b = document.querySelector('.td-themebtn').getBoundingClientRect(); const hit = document.elementFromPoint(b.x + b.width / 2, b.y + b.height / 2); return b.width > 0 && !!hit && !!hit.closest('.td-themebtn'); })(),
    wall: JSON.stringify(document.querySelector('.backdrop').getBoundingClientRect()),
  }));
  const top = await worn();
  await page.evaluate(() => { const t = document.getElementById('tube'); t.scrollTo({ top: t.scrollHeight / 2, behavior: 'instant' }); });
  await page.waitForTimeout(350);
  const half = await worn();
  check('reduced motion: the theme still follows the scroll', half.theme !== top.theme, `${top.theme} -> ${half.theme}`);
  check('reduced motion: the picker is there past the headline', half.picker && top.picker, `top=${top.picker} half=${half.picker}`);
  check('reduced motion: nothing drifts', top.wall === half.wall, `${top.wall} -> ${half.wall}`);
  await calm.close();
}

/* ---- 5. no page scrolls sideways, at any width Parker uses ------------- */
for (const k of KIOSKS) {
  const page = await ctx.newPage();
  for (const v of VIEWPORTS) {
    await page.setViewportSize({ width: v.w, height: v.h });
    await page.goto(BASE + k.path, { waitUntil: 'domcontentloaded' });
  await page.waitForTimeout(350);   // let the strip mount and the wall paint
    const over = await page.evaluate(() =>
      Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth));
    check(`${k.id} @ ${v.w}x${v.h}: no horizontal overflow`, over <= 1, `${over}px`);
  }
  await page.close();
}

await browser.close();

console.log(`\n${pass} passed, ${fail} failed`);
if (fail) {
  console.log('\nFailures:');
  for (const f of failures) console.log('  ✕ ' + f);
  process.exit(1);
}
console.log('All kiosk checks green.');
