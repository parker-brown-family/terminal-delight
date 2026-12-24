// Isolated headless Chromium; no live desktop, extension, browser profile or dependency.
// Exit 0 passed, 1 failed, 77 skipped because this machine lacks Chromium or Node 22+.
// A skip is reported as a skip: it is never a pass.
// `node tests/browser.mjs path/to/brief.html` also checks that page: a note control on every h2 and
// figure, no page overflow and no clipped SVG text at 968 and 390 px, with screenshots in BRIEF_QA_DIR.
import assert from 'node:assert/strict';
import { spawn, spawnSync, execFileSync } from 'node:child_process';
import { once } from 'node:events';
import { accessSync, constants, mkdtempSync, readFileSync, writeFileSync, rmSync, mkdirSync, copyFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { delimiter, dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

function executable(path) { try { accessSync(path, constants.X_OK); return true; } catch { return false; } }
function findChromium() {
  if (process.env.CHROMIUM) return executable(process.env.CHROMIUM) ? process.env.CHROMIUM : null;
  for (const name of ['chromium', 'chromium-browser', 'google-chrome', 'google-chrome-stable', 'chrome'])
    for (const dir of (process.env.PATH || '').split(delimiter)) if (dir && executable(join(dir, name))) return join(dir, name);
  const mac = '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
  return executable(mac) ? mac : null;
}
const browserPath = findChromium();
if (typeof WebSocket === 'undefined' || !browserPath) {
  console.error('SKIPPED: ' + (typeof WebSocket === 'undefined' ? 'Node ' + process.versions.node + ' has no built-in WebSocket; use Node 22+'
    : 'no Chromium or Chrome found; set CHROMIUM=/path/to/browser') + '. Nothing was verified.');
  process.exit(77);
}
const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const work = mkdtempSync(join(tmpdir(), 'briefing-browser-'));
const report = process.env.BRIEF_QA_DIR || join(tmpdir(), 'briefing-qa');
mkdirSync(report, { recursive: true });
const helper = join(root, 'scripts/brief.py');
const file = join(work, 'example.html');
copyFileSync(join(root, 'examples/engineering.html'), file);
const chromium = spawn(browserPath, [
  '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
  '--no-first-run', '--no-default-browser-check', '--remote-debugging-port=0',
  '--user-data-dir=' + join(work, 'profile'), 'about:blank',
], { stdio: ['ignore', 'ignore', 'pipe'] });
let ws;
try {
  const endpoint = await new Promise((done, fail) => {
    let log = '';
    const timer = setTimeout(() => fail(new Error('Chromium endpoint timeout: ' + log.slice(-600))), 15000);
    chromium.once('error', fail);
    chromium.stderr.on('data', data => {
      log += data;
      const m = log.match(/DevTools listening on (ws:\/\/\S+)/);
      if (m) { clearTimeout(timer); done(m[1]); }
    });
  });
  ws = new WebSocket(endpoint);
  await once(ws, 'open');
  const pending = new Map();
  let serial = 0;
  ws.onmessage = ({ data }) => {
    const msg = JSON.parse(String(data));
    if (pending.has(msg.id)) {
      const { done, fail, timer } = pending.get(msg.id);
      pending.delete(msg.id); clearTimeout(timer);
      if (msg.error) fail(new Error(JSON.stringify(msg.error)));
      else done(msg.result);
    }
  };
  function send(method, params = {}, sessionId) {
    const id = ++serial;
    return new Promise((done, fail) => {
      const timer = setTimeout(() => { pending.delete(id); fail(new Error('CDP timeout: ' + method)); }, 10000);
      pending.set(id, { done, fail, timer });
      ws.send(JSON.stringify({ id, method, params, ...(sessionId ? { sessionId } : {}) }));
    });
  }
  const { targetId } = await send('Target.createTarget', { url: 'about:blank' });
  const { sessionId } = await send('Target.attachToTarget', { targetId, flatten: true });
  const call = (method, params) => send(method, params, sessionId);
  await call('Page.enable');
  await call('Page.addScriptToEvaluateOnNewDocument', { source: 'window.BRIEF_READING_HOST={recording:false};' });
  async function evaluate(expression) {
    const out = await call('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true });
    if (out.exceptionDetails) throw new Error(JSON.stringify(out.exceptionDetails));
    return out.result.value;
  }
  // The section rail's grip is six small dots. A page's own `svg { width: 100% }` once drew them
  // as six circles as wide as the panel, on every brief built from the scaffold. A page with no
  // rail has nothing to measure, and says so by returning null.
  async function gripKeepsItsSize(where) {
    const grip = await evaluate(`(()=>{const s=document.querySelector('nav.sections .rail-grip svg');
      if(!s) return null; const r=s.getBoundingClientRect(); return {w:Math.round(r.width),h:Math.round(r.height)};})()`);
    if (grip) assert.ok(grip.w <= 12 && grip.h <= 18, `the section rail's grip icon is ${grip.w}x${grip.h} px in ${where}; it should be 10x16`);
    return grip;
  }
  async function navigate(path) {
    await call('Page.navigate', { url: /^https?:\/\//.test(path) ? path : pathToFileURL(path).href });
    const until = Date.now() + 10000;
    while (Date.now() < until) {
      if (await evaluate("document.readyState==='complete' && !!document.querySelector('h2.notable')")) return;
      await new Promise(done => setTimeout(done, 50));
    }
    throw new Error('page did not initialize');
  }
  await navigate(file);
  const coverage = await evaluate(`({
    headings:[...document.querySelectorAll('h2')].map(e=>[e.id,e.dataset.nid,!!e.querySelector(':scope > .note-btn')]),
    figures:[...document.querySelectorAll('figure')].map(e=>[e.id,e.dataset.nid,!!e.querySelector(':scope > .note-btn')]),
    opening:!!document.querySelector('#top > .note-btn'),
    openingTitle:document.getElementById('top')?.dataset.ntitle,
    duplicates:[...document.querySelectorAll('[id]')].map(e=>e.id).filter((id,i,a)=>a.indexOf(id)!==i)
  })`);
  assert.equal(coverage.opening, true, 'the title and first line take a note');
  assert.match(coverage.openingTitle, /^A Comment's Return You leave a comment/);
  assert.equal(coverage.headings.length, 4);
  assert.equal(coverage.figures.length, 3);
  for (const [id, target, button] of [...coverage.headings, ...coverage.figures]) {
    assert.equal(target, id); assert.equal(button, true);
  }
  assert.deepEqual(coverage.duplicates, []);
  const words = "Keep this comment on the return section. <script id='report-notes'> is a literal example.";
  await evaluate(`document.querySelector('#sec-return > .note-btn').click();
    document.getElementById('note-text').value=${JSON.stringify(words)};
    document.querySelector('#d-note [data-note-action="add"]').click();
    document.getElementById('d-note').close();`);
  await navigate(file);
  assert.equal(await evaluate("document.getElementById('note-count').textContent"), '1');
  // A person's click carries user activation, which the clipboard requires; a scripted click does not.
  await call('Browser.grantPermissions', { permissions: ['clipboardReadWrite', 'clipboardSanitizedWrite'] }).catch(e => console.error('grantPermissions:', e.message));
  const at = await evaluate("(()=>{const r=document.getElementById('btn-export').getBoundingClientRect();return {x:r.x+r.width/2,y:r.y+r.height/2};})()");
  for (const type of ['mousePressed', 'mouseReleased']) await call('Input.dispatchMouseEvent', { type, x: at.x, y: at.y, button: 'left', clickCount: 1 });
  await new Promise(r => setTimeout(r, 300));
  await new Promise(r => setTimeout(r, 300));
  const oneClick = await evaluate("({why:document.getElementById('export-est').textContent,toast:!!document.querySelector('.notes-toast.on'),text:(document.querySelector('.notes-toast')||{}).textContent||'',dialog:document.getElementById('d-export').open})");
  assert.ok(oneClick.toast && !oneClick.dialog, 'Copy map copies on one click and says so, without opening the dialog: ' + JSON.stringify(oneClick));
  assert.match(oneClick.text, /Note map copied/);
  const map = await evaluate(`document.getElementById('btn-export').click();
    document.getElementById('export-out').value;`);
  assert.match(map, /\[sec-return\]/);
  assert.match(map, /Keep this comment on the return section\./);
  await evaluate("document.getElementById('d-export').close()");
  // The text a reader pastes back into a chat resolves against the page it came from.
  const pasted = spawnSync('python3', [helper, 'resolve', file, '-'], { input: 'My notes:\n' + map, encoding: 'utf8' });
  assert.equal(pasted.status, 0, pasted.stderr);
  const pastedMap = JSON.parse(pasted.stdout);
  assert.equal(pastedMap.source, 'copy-map');
  assert.deepEqual(pastedMap.comments.map(c => [c.target, c.status]), [['sec-return', 'resolved']]);
  await evaluate(`document.getElementById('evidence-depth').value='1';document.getElementById('evidence-depth').dispatchEvent(new Event('change'));`);
  const snapshot = await evaluate(`(()=>{const detail={};document.dispatchEvent(new CustomEvent('decision-brief:snapshot',{detail}));return detail.html;})()`);
  writeFileSync(file, snapshot);
  writeFileSync(join(report, 'snapshot.html'), snapshot);
  const exported = JSON.parse(execFileSync('python3', [helper, 'feedback', file], { encoding: 'utf8' }));
  const savedMap = join(work, 'example.feedback.json');
  writeFileSync(savedMap, JSON.stringify(exported));
  let resolved = JSON.parse(execFileSync('python3', [helper, 'resolve', file, savedMap], { encoding: 'utf8' }));
  assert.equal(resolved.comments[0].status, 'resolved');
  await navigate(file);
  assert.equal(await evaluate("document.querySelectorAll('#sec-return > .note-btn').length"), 1);
  const layout = [];
  for (const width of [968, 390]) {
    await call('Emulation.setDeviceMetricsOverride', { width, height: 1000, deviceScaleFactor: 1, mobile: false });
    const metrics = await evaluate(`({width:innerWidth,overflow:document.documentElement.scrollWidth>innerWidth,
      clipped:[...document.querySelectorAll('svg[viewBox]')].flatMap(svg=>{const v=svg.viewBox.baseVal;return [...svg.querySelectorAll('text')].filter(t=>{const b=t.getBBox();return b.x<v.x-1||b.x+b.width>v.x+v.width+1||b.y<v.y-1||b.y+b.height>v.y+v.height+1;}).map(t=>t.textContent);})})`);
    assert.equal(metrics.width, width); assert.equal(metrics.overflow, false); assert.deepEqual(metrics.clipped, []);
    await gripKeepsItsSize('the example, at ' + width + ' px');
    const image = await call('Page.captureScreenshot', { format: 'png', captureBeyondViewport: false });
    writeFileSync(join(report, 'brief-' + width + '.png'), Buffer.from(image.data, 'base64'));
    await evaluate("document.getElementById('fig-resolution').scrollIntoView({behavior:'instant',block:'start'})");
    const mechanism = await call('Page.captureScreenshot', { format: 'png', captureBeyondViewport: false });
    writeFileSync(join(report, 'brief-mechanism-' + width + '.png'), Buffer.from(mechanism.data, 'base64'));
    await evaluate("scrollTo({top:0,behavior:'instant'})");
    layout.push(metrics);
  }
  await evaluate(`document.getElementById('evidence-depth').value='1';document.getElementById('evidence-depth').dispatchEvent(new Event('change'));`);
  assert.deepEqual(await evaluate("[...document.querySelectorAll('[data-depth]')].map(e=>!e.hidden)"), [true, false, false]);
  // Rebuild the saved file after a rename. The old comment key and text must remain.
  const source = join(work, 'renamed.src.html');
  writeFileSync(source, readFileSync(join(root, 'examples/engineering.src.html'), 'utf8').replace('02</span> The Return', '02</span> Returning Feedback'));
  execFileSync('python3', [helper, 'html', source, file, '--id', 'reader-feedback-html', '--purpose', 'engineering']);
  await navigate(file);
  assert.equal(await evaluate("document.getElementById('sec-return').dataset.nid"), 'sec-return');
  assert.equal(await evaluate("document.getElementById('note-count').textContent"), '1');
  const retained = JSON.parse(execFileSync('python3', [helper, 'feedback', file], { encoding: 'utf8' }));
  assert.equal(retained.document.revision, null);
  assert.equal(retained.comments[0].target, 'sec-return');
  assert.equal(retained.comments[0].text, words);
  assert.match(await evaluate("document.getElementById('brief-feedback-status').textContent"), /Earlier feedback needs review/);
  writeFileSync(source, readFileSync(source, 'utf8').replaceAll('sec-return', 'sec-replacement'));
  execFileSync('python3', [helper, 'html', source, file, '--id', 'reader-feedback-html', '--purpose', 'engineering']);
  await navigate(file);
  assert.match(await evaluate("document.getElementById('brief-feedback-status').textContent"), /sec-return/);
  const orphanMap = await evaluate("document.getElementById('btn-export').click();document.getElementById('export-out').value");
  assert.match(orphanMap, /\[sec-return\] UNRESOLVED/);
  assert.match(orphanMap, /Keep this comment on the return section\./);
  await evaluate("document.getElementById('d-export').close()");
  const orphaned = spawnSync('python3', [helper, 'resolve', file, '-'], { input: orphanMap, encoding: 'utf8' });
  assert.equal(orphaned.status, 2, orphaned.stderr);
  const kept = JSON.parse(orphaned.stdout).comments.find(c => c.target === 'sec-return');
  assert.deepEqual(kept.reasons, ['revision_unknown', 'target_missing']);
  assert.match(kept.text, /Keep this comment on the return section\./);
  assert.equal(await evaluate('window.BriefReading.enabled'),false,'automated document probes disable human recording');
  assert.equal(await evaluate('window.BriefReading.record().sessions.length'),0,'automated probe creates no human session');
  const result = { copyMapResolves: true, copyMapOrphanNeedsReview: true, passed: true, coverage, layout, commentReloadExport: true, snapshotRevision: true, evidenceDepthSnapshot: true, literalScriptComment: true, rebuildAfterRename: true, missingTargetVisibleAndExported: true, isolation: 'separate headless Chromium with temporary profile' };
  if (process.argv[2]) {
    const extraPage = process.env.BRIEF_REVIEW_URL || resolve(process.argv[2]);
    if (process.env.BRIEF_CLOCK_QA || process.env.BRIEF_EXPOSURE_QA) await call('Page.addScriptToEvaluateOnNewDocument', {source:'window.BRIEF_READING_HOST={recording:true};'});
    await navigate(extraPage);
    if (process.env.BRIEF_EXPOSURE_QA) {
      const observations=[];
      await call('Page.bringToFront');
      // This branch measures geometry with a controlled active host. The separate
      // clock branch tests real focus/tab transitions without focus emulation.
      await call('Emulation.setFocusEmulationEnabled',{enabled:true});
      for(const width of [1530,968,390]) {
        await call('Emulation.setDeviceMetricsOverride',{width,height:900,deviceScaleFactor:1,mobile:false});
        await call('Page.bringToFront');
        await evaluate(`(()=>{const nav=document.querySelector('nav.sections'),box=document.getElementById('sec-file').closest('section');scrollTo({top:box.getBoundingClientRect().top+scrollY,behavior:'instant'});})()`);
        await new Promise(done=>setTimeout(done,150));
        assert.equal(await evaluate("document.hasFocus()&&document.visibilityState==='visible'"),true,'geometry measurement requires an active host');
        const before=await evaluate(`(()=>{window.BriefReading.checkpoint();return window.BriefReading.record().sessions.at(-1).targets;})()`);
        await new Promise(done=>setTimeout(done,1400));
        const after=await evaluate(`(()=>{window.BriefReading.checkpoint();return window.BriefReading.record().sessions.at(-1).targets;})()`);
        const delta=Object.fromEntries(after.map(t=>[t.anchor,t.visible_ms-before.find(b=>b.anchor===t.anchor).visible_ms]));
        assert.equal(delta['sec-native'],0,'previous section is fully offscreen and must stop');
        assert.equal(delta['fig-native'],0,'previous figure is offscreen and must stop');
        assert.ok(delta['sec-file']>=1000,'the onscreen section continues: '+JSON.stringify({width,delta}));
        const ticking=await evaluate("[...document.querySelectorAll('nav.sections .reading-now')].map(a=>a.dataset.readingAnchor)");
        assert.ok(ticking.includes('sec-file'),'onscreen section is marked as counting');
        assert.ok(!ticking.includes('sec-native')&&!ticking.includes('fig-native'),'offscreen saved totals are not marked as counting');
        assert.equal(await evaluate("document.querySelector('nav.sections [aria-current]').dataset.readingAnchor"),'sec-file','rail follows the main exposed section instead of a previous sliver');
        observations.push({width,delta,ticking});
      }
      await call('Emulation.setDeviceMetricsOverride',{width:1530,height:900,deviceScaleFactor:1,mobile:false});
      await evaluate("scrollTo({top:document.getElementById('sec-file').closest('section').getBoundingClientRect().top+scrollY-100,behavior:'instant'})");
      await new Promise(done=>setTimeout(done,100));
      assert.equal(await evaluate("document.querySelector('nav.sections [aria-current]').dataset.readingAnchor"),'sec-file','a previous section sliver does not take the current highlight');
      result.actualBriefExposure=observations;
    } else if (process.env.BRIEF_CLOCK_QA) {
      await call('Page.bringToFront');
      await call('Emulation.setDeviceMetricsOverride', {width:1280,height:900,deviceScaleFactor:1,mobile:false});
      assert.equal(await evaluate('window.BriefReading.enabled'),true);
      assert.equal(await evaluate('document.hasFocus()'),true);
      assert.equal(await evaluate('document.visibilityState'),'visible');
      await evaluate("scrollTo({top:0,behavior:'instant'})");
      await new Promise(done=>setTimeout(done,1300));
      await evaluate('window.BriefReading.checkpoint()');
      const beforeModal=await evaluate("window.BriefReading.record().sessions.at(-1).targets.find(t=>t.anchor==='top').visible_ms");
      assert.ok(beforeModal>=1000,'foreground exposure is actually timed');
      const otherTarget=await send('Target.createTarget',{url:'about:blank'});
      const otherSession=await send('Target.attachToTarget',{targetId:otherTarget.targetId,flatten:true});
      await send('Page.bringToFront',{},otherSession.sessionId);
      await new Promise(done=>setTimeout(done,100));
      assert.equal(await evaluate('document.hasFocus()'),false);
      assert.equal(await evaluate("document.querySelectorAll('nav.sections .reading-now').length"),0,'inactive tab has no counting indicators');
      const away=await evaluate("window.BriefReading.record().sessions.at(-1).targets.find(t=>t.anchor==='top').visible_ms");
      await new Promise(done=>setTimeout(done,1300));
      assert.equal(await evaluate("window.BriefReading.record().sessions.at(-1).targets.find(t=>t.anchor==='top').visible_ms"),away,'another active tab pauses recording');
      await call('Page.bringToFront');
      await send('Target.closeTarget',{targetId:otherTarget.targetId});
      await evaluate("document.querySelector('#sec-one > .note-btn').click()");
      await new Promise(done=>setTimeout(done,50));
      const paused=await evaluate("window.BriefReading.record().sessions.at(-1).targets.find(t=>t.anchor==='top').visible_ms");
      await new Promise(done=>setTimeout(done,1200));
      assert.equal(await evaluate("window.BriefReading.record().sessions.at(-1).targets.find(t=>t.anchor==='top').visible_ms"),paused,'covering dialog pauses background exposure');
      await evaluate("document.getElementById('note-text').value='Browser clock test note.';document.querySelector('#d-note [data-note-action=add]').click();document.getElementById('d-note').close();");
      await new Promise(done=>setTimeout(done,150));
      await evaluate('window.BriefReading.checkpoint()');
      const deadline=Date.now()+10000;
      while(Date.now()<deadline&&!await evaluate("document.querySelector('.notes-persistence').textContent==='Saved to original HTML'"))await new Promise(done=>setTimeout(done,50));
      assert.equal(await evaluate("document.querySelector('.notes-persistence').textContent"),'Saved to original HTML');
      await navigate(extraPage);
      assert.equal(await evaluate("JSON.parse(document.getElementById('report-notes').textContent)['sec-one'][0].text"),'Browser clock test note.');
      assert.ok(await evaluate("JSON.parse(document.getElementById('report-reading').textContent).sessions.some(s=>s.targets.some(t=>t.visible_ms>0))"));
      const rail=await evaluate("(()=>{const n=document.querySelector('nav.sections'),y=n.getBoundingClientRect().top;scrollTo({top:800,behavior:'instant'});return {position:getComputedStyle(n).position,before:y,after:n.getBoundingClientRect().top};})()");
      assert.equal(rail.position,'fixed');assert.equal(rail.before,rail.after,'floating rail follows viewport');
      // The floating rail, driven by real input events (Parker, 2026-11-11: right side, grip, drag,
      // resize, 35% tall, one vertical scrollbar, the wheel over it never scrolls the page).
      await evaluate("localStorage.removeItem('brief-rail-geometry');location.reload()");
      await new Promise(done=>setTimeout(done,600));
      const box=await evaluate(`(()=>{const n=document.querySelector('nav.sections'),r=n.getBoundingClientRect(),l=n.querySelector('.rail-list');
        return {iw:innerWidth,float:n.classList.contains('rail-float'),grip:!!n.querySelector('.rail-grip svg'),right:innerWidth-r.right,top:r.top,left:r.left,h:r.height,vh:innerHeight,
          xOverflow:l.scrollWidth>l.clientWidth,ox:getComputedStyle(l).overflowX,oy:getComputedStyle(l).overflowY};})()`);
      assert.ok(box.float&&box.grip,'the rail is a floating panel with a grip icon');
      assert.ok(box.right<40&&box.left>box.iw/2,'docked on the right');
      assert.ok(Math.abs(box.h-0.35*box.vh)<4,'35% of the window tall by default');
      assert.equal(box.ox,'hidden');assert.equal(box.oy,'auto');assert.equal(box.xOverflow,false,'no horizontal scrolling');
      const wx=box.left+60,wy=box.top+box.h/2,page0=await evaluate('scrollY');
      await call('Input.dispatchMouseEvent',{type:'mouseWheel',x:wx,y:wy,deltaX:0,deltaY:400});
      await new Promise(done=>setTimeout(done,250));
      assert.equal(await evaluate('scrollY'),page0,'the wheel over the rail leaves the page where it was');
      const gx=box.left+40,gy=box.top+14;
      await call('Input.dispatchMouseEvent',{type:'mousePressed',x:gx,y:gy,button:'left',buttons:1,clickCount:1});
      await call('Input.dispatchMouseEvent',{type:'mouseMoved',x:gx-300,y:gy+120,button:'left',buttons:1});
      await call('Input.dispatchMouseEvent',{type:'mouseReleased',x:gx-300,y:gy+120,button:'left',buttons:0,clickCount:1});
      const moved=await evaluate("(()=>{const r=document.querySelector('nav.sections').getBoundingClientRect();return {left:r.left,top:r.top,w:r.width,h:r.height,saved:!!localStorage.getItem('brief-rail-geometry')};})()");
      assert.ok(Math.abs(moved.left-(box.left-300))<3&&Math.abs(moved.top-(box.top+120))<3&&moved.saved,'the grip drags the panel and the place is remembered');
      const sx=moved.left+moved.w-10,sy=moved.top+moved.h-10;
      await call('Input.dispatchMouseEvent',{type:'mousePressed',x:sx,y:sy,button:'left',buttons:1,clickCount:1});
      await call('Input.dispatchMouseEvent',{type:'mouseMoved',x:sx+80,y:sy+60,button:'left',buttons:1});
      await call('Input.dispatchMouseEvent',{type:'mouseReleased',x:sx+80,y:sy+60,button:'left',buttons:0,clickCount:1});
      const sized=await evaluate("(()=>{const r=document.querySelector('nav.sections').getBoundingClientRect();return {w:r.width,h:r.height};})()");
      assert.ok(Math.abs(sized.w-(moved.w+80))<3&&Math.abs(sized.h-(moved.h+60))<3,'the corner resizes the panel');
      // Folded and left near the foot of the window, it opens upwards, and its title bar stays under the pointer
      // (Parker, 2026-12-17: "expand upwards or downwards depending on where it is").
      const bar="(()=>{const n=document.querySelector('nav.sections'),r=n.getBoundingClientRect(),g=n.querySelector('.rail-grip').getBoundingClientRect(),f=n.querySelector('.rail-fold').getBoundingClientRect(),l=n.querySelector('.rail-list').getBoundingClientRect();return {top:r.top,bottom:r.bottom,h:r.height,left:g.left,gy:g.top,fx:f.left+f.width/2,fy:f.top+f.height/2,list:l.height,listTop:l.top,vh:innerHeight};})()";
      const press=async(x,y,to)=>{await call('Input.dispatchMouseEvent',{type:'mousePressed',x,y,button:'left',buttons:1,clickCount:1});if(to)await call('Input.dispatchMouseEvent',{type:'mouseMoved',x:to[0],y:to[1],button:'left',buttons:1});await call('Input.dispatchMouseEvent',{type:'mouseReleased',x:to?to[0]:x,y:to?to[1]:y,button:'left',buttons:0,clickCount:1});};
      const open0=await evaluate(bar);
      await press(open0.fx,open0.fy);
      let shut=await evaluate(bar);assert.ok(shut.h<60,'folds to its title bar');
      await press(shut.left+30,shut.gy+14,[shut.left-370,shut.vh-50]);
      shut=await evaluate(bar);await press(shut.fx,shut.fy);
      const up=await evaluate(bar);
      assert.ok(Math.abs(up.gy-shut.gy)<2,'the title bar stays where it was');
      assert.ok(up.listTop<up.gy&&up.top>=0&&up.bottom<=up.vh,'near the foot of the window the sections open upwards, all of them on screen');
      assert.ok(Math.abs(up.h-open0.h)<3,`it opens to the height it had, not the height of its bar: ${up.h} for ${open0.h}`);
      await press(up.fx,up.fy);shut=await evaluate(bar);
      assert.ok(Math.abs(shut.gy-up.gy)<2,'folding leaves the title bar where it was');
      await press(shut.left+30,shut.gy+14,[shut.left+30,70]);
      shut=await evaluate(bar);await press(shut.fx,shut.fy);
      const down=await evaluate(bar);
      assert.ok(Math.abs(down.gy-shut.gy)<2&&down.listTop>down.gy&&down.bottom<=down.vh,'near the top they open downwards');
      // Moved somewhere tight and back, it has the height it had.
      await press(down.left+30,down.gy+14,[down.left+30,down.vh/2]);
      let mid=await evaluate(bar);await press(mid.left+30,mid.gy+14,[mid.left+60,mid.gy+14]);
      mid=await evaluate(bar);await press(mid.left+30,mid.gy+14,[down.left+30,down.gy+14]);
      const back=await evaluate(bar);assert.ok(Math.abs(back.h-down.h)<3,`moving it forgets nothing: ${back.h} for ${down.h}`);
      // Dropped open over the foot of the window, it turns over instead of hanging off the edge.
      await press(down.left+30,down.gy+14,[down.left+30,down.vh-60]);
      const turned=await evaluate(bar);assert.ok(turned.bottom<=turned.vh&&turned.listTop<turned.gy,'dropped low while open, it turns to open upwards');
      await evaluate("document.querySelector('.rail-grip').dispatchEvent(new MouseEvent('dblclick',{bubbles:true}))");
      const docked=await evaluate("(()=>{const r=document.querySelector('nav.sections').getBoundingClientRect();return {right:innerWidth-r.right,saved:localStorage.getItem('brief-rail-geometry')};})()");
      assert.ok(docked.right<40&&docked.saved===null,'a double-click on the grip docks it on the right again');
      const map=await evaluate("document.getElementById('btn-export').click();document.getElementById('export-out').value");
      assert.ok(await evaluate("window.BriefReading.describe().every(t=>Number.isInteger(t.words)&&t.words>=0)"),'describe() gives the native reader a word count per target');assert.match(map,/VISIBLE TIME/);assert.match(map,/(Scrolled past: |Nothing scrolled past)/,'Copy map names what was scrolled past');assert.match(map,/\[top\] .* (had time|PASSED|UNSEEN|not measured)/,'each passage carries its verdict');assert.match(map,/Browser clock test note/);
      await evaluate("document.getElementById('d-export').close()");
      const portable = await evaluate(`(()=>{const detail={};document.dispatchEvent(new CustomEvent('decision-brief:snapshot',{detail}));return detail.html;})()`);
      assert.doesNotMatch(portable, /<script[^>]*data-review-connection/);
      assert.doesNotMatch(portable, /window\.BRIEF_REVIEW=Object\.freeze/);
      assert.ok(!portable.includes(new URL(extraPage).pathname),'export removes the temporary connection token');
      const portableFile=join(report,'portable-export.html');
      writeFileSync(portableFile,portable);
      await navigate(portableFile);
      assert.equal(await evaluate('typeof window.BRIEF_REVIEW'),'undefined','export opens without a stale server connection');
      result.realBrowserClock={foregroundTime:true,inactiveTabPauses:true,modalPauses:true,noteAndTimeReopen:true,railFollows:true,railFloats:true,copyMap:true};
    } else if (process.env.BRIEF_REVIEW_URL) {
      assert.equal(await evaluate("document.getElementById('demo-save').disabled"), false);
      await evaluate("document.getElementById('demo-save').click()");
      const deadline = Date.now() + 10000;
      while (Date.now() < deadline && !await evaluate("document.getElementById('demo-status').dataset.saved==='true'"))
        await new Promise(done => setTimeout(done, 50));
      assert.equal(await evaluate("document.getElementById('demo-status').dataset.saved"), 'true', await evaluate("document.getElementById('demo-status').textContent"));
      await navigate(extraPage);
      assert.equal(await evaluate("document.getElementById('demo-value').textContent"), '0:12 · saved in this HTML');
      result.reviewOriginalSaveReopen = true;
    }
    // Decisions as well as headings and figures: a grill that cannot carry a note has failed at its one job.
    const targets = await evaluate("[...document.querySelectorAll('h2,figure,.grill .ask,.grill-q,.grill .q:not(.ask .q)')].map(e=>({id:e.id,target:e.dataset.nid,button:!!e.querySelector(':scope > .note-btn'),concur:e.matches('.choice')?null:e.matches('.ask,.grill-q,.grill .q')?e.classList.contains('concurrable'):null,choice:e.matches('.choice')?{stamp:!!e.querySelector('.concur-zone'),cards:e.querySelectorAll('.options[role=radiogroup] > .option[role=radio][tabindex=\"0\"]').length}:null}))");
    assert.ok(targets.length > 0);
    for (const t of targets) { assert.equal(t.id, t.target); assert.equal(t.button, true); if (t.concur !== null) assert.equal(t.concur, true, t.id + ' takes no CONCUR');
      // A choice is answered by picking one of its cards, which take the keyboard; it takes no stamp.
      if (t.choice) { assert.equal(t.choice.stamp, false, t.id + ' is a choice and takes no CONCUR'); assert.ok(t.choice.cards >= 2, t.id + ' has pickable option cards'); } }
    assert.equal(await evaluate("!!document.querySelector('h1.notable, .opening.notable, .lede.notable')"), true, 'the title and first line take a note');
    const sheet = await evaluate(`(()=>{const o=document.querySelector('[data-dlg]');if(!o)return null;o.click();const d=document.getElementById(o.dataset.dlg);const opened=d.open;d.querySelector('[data-close]').click();return [opened,d.open];})()`);
    if (sheet) assert.deepEqual(sheet, [true, false], 'a dialog opens from its button and closes again');
    const extraLayout = [];
    for (const width of [968, 390]) {
      await call('Emulation.setDeviceMetricsOverride', { width, height: 1000, deviceScaleFactor: 1, mobile: false });
      const m = await evaluate(`({width:innerWidth,overflow:document.documentElement.scrollWidth>innerWidth,
        clipped:[...document.querySelectorAll('svg[viewBox]')].flatMap(svg=>{const v=svg.viewBox.baseVal;return [...svg.querySelectorAll('text')].filter(t=>{const b=t.getBBox();return b.x<v.x-1||b.x+b.width>v.x+v.width+1||b.y<v.y-1||b.y+b.height>v.y+v.height+1;}).map(t=>t.textContent);})})`);
      assert.equal(m.width, width); assert.equal(m.overflow, false); assert.deepEqual(m.clipped, [], 'SVG text outside its viewBox');
      await gripKeepsItsSize(process.argv[2] + ', at ' + width + ' px');
      await evaluate("scrollTo({top:0,behavior:'instant'})");
      const shot = await call('Page.captureScreenshot', { format: 'png', captureBeyondViewport: false });
      writeFileSync(join(report, 'review-' + width + '.png'), Buffer.from(shot.data, 'base64'));
      extraLayout.push(m);
    }
    result.additionalPage = { targets, layout: extraLayout };
  }
  writeFileSync(join(report, 'browser.json'), JSON.stringify(result, null, 2) + '\n');
  console.log(JSON.stringify(result, null, 2));
  console.log('QA images and result: ' + report);
} finally {
  if (ws) ws.close();
  chromium.kill('SIGTERM');
  await Promise.race([once(chromium, 'exit'), new Promise(done => setTimeout(done, 1500))]);
  if (chromium.exitCode === null) chromium.kill('SIGKILL');
  rmSync(work, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
}
