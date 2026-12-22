/* decision-brief — the thing being noted comes forward.
 *
 * Parker, 2026-12-17, on a note box that blurred the very passage it was about: "we need to see
 * the element that we're annotating ... brings forward the element so that it fills the entire
 * screen ... everything else fades into out of focus, and then the annotation comes out as part
 * of this." And for sound and video: "highlight really specific segments of the media".
 *
 * Goes inline after notes.js, or runs beside an older page's own notes.js (Artifactory does
 * that). It needs nothing from that script: it watches #d-note open, and takes over from there.
 *
 *   1. THE LIVE ELEMENT COMES FORWARD, NEVER A COPY. popover="manual" lifts it into the browser's
 *      top layer without moving it in the document, so it keeps its own styles, a video keeps its
 *      place, and no ancestor's overflow or transform can clip it. A blank of the same size holds
 *      its room. Closing puts everything back as it was.
 *   2. SOUND AND VIDEO GET A TIMELINE: a range to the hundredth of a second that plays round and
 *      round, and, on a video, stills with boxes drawn on them.
 *
 * WHAT IS SAVED IS THE NOTE'S OWN TEXT, as a pick on a choice is, so every program that writes or
 * reads notes carries it and the format does not change:
 *
 *   [film.mp4 0:14.00–0:21.00; still 0:17.42 box 32%,10% to 58%,40%] The cut lands late.
 *
 * Times are the media's own clock. A box is left,top to right,bottom, in percent of the frame. A
 * still is a time, not a picture: whoever reads the note takes the frame from the file itself.
 *
 * Nothing in this file may contain the literal closing script tag; see notes.js.
 */
(function () {
  'use strict';
  var root = document.documentElement;
  if (root.hasAttribute('data-fwd') || !HTMLElement.prototype.showPopover) return;   // an older browser keeps the plain box
  root.setAttribute('data-fwd', '');

  var CSS = `
  .fwd-shade,.fwd-stage{position:fixed;inset:0;width:100%;height:100%;max-width:none;max-height:none;margin:0;padding:0;border:0;overflow:visible;background:none}
  .fwd-shade{background:color-mix(in srgb,var(--bg0,#0b0d12) 66%,transparent);backdrop-filter:blur(14px) saturate(.8)}
  .fwd-stage{pointer-events:none;color:inherit}
  .fwd-stage>*{pointer-events:auto}
  [data-fwd-el] .note-btn{display:none!important}
  [data-fwd-el]{overscroll-behavior:contain}
  [data-fwd-row]{outline:2px solid var(--warning,#e8b04a);outline-offset:-2px}
  .fwd-stage>dialog#d-note{position:fixed;box-sizing:border-box;inset:auto;margin:0;max-width:none;max-height:none;display:flex;flex-direction:column;overflow:hidden;animation:none}
  .fwd-stage>#d-note .dlg-head{display:flex;justify-content:space-between;gap:16px;padding:11px 18px;align-items:center;flex:none;position:static}
  .fwd-stage>#d-note .dlg-head>div{display:flex;align-items:baseline;gap:12px;min-width:0}
  .fwd-stage>#d-note #note-anchor{margin:0}
  .fwd-stage>#d-note h3{font-size:16px;margin:0;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
  .fwd-stage>#d-note .dlg-body{flex:1;min-height:0;max-height:none;overflow:hidden;padding:14px 18px 16px;display:grid;gap:10px 18px}
  .fwd-stage>#d-note #note-text{height:100%;min-height:76px;margin:0;resize:none;box-sizing:border-box}
  .fwd-stage>#d-note .note-actions{margin:0}
  .fwd-stage>#d-note #note-list{margin:0;min-height:0;overflow-y:auto;overscroll-behavior:contain}
  .fwd-stage>#d-note #note-none{margin:0}
  .fwd-tool,.fwd-tool *{box-sizing:border-box}
  .fwd-stage>#d-note.fwd-dock .dlg-body{grid-template:"tool tool" auto "text list" 1fr "acts list" auto/minmax(0,1.7fr) minmax(0,1fr)}
  .fwd-stage>#d-note.fwd-side .dlg-body{grid-template:"tool" auto "list" minmax(0,1fr) "text" minmax(90px,150px) "acts" auto/minmax(0,1fr)}
  .fwd-stage>#d-note .fwd-tool{grid-area:tool}
  .fwd-stage>#d-note #note-text{grid-area:text}
  .fwd-stage>#d-note .note-actions{grid-area:acts}
  .fwd-stage>#d-note :is(#note-list,#note-none){grid-area:list}
  .fwd-tool [hidden]{display:none!important}
  .fwd-tool{display:grid;gap:8px;font:12px/1.3 var(--mono,ui-monospace,monospace);color:var(--fg,#ddd);min-width:0}
  .fwd-tool :is(button,input){font:inherit;color:inherit}
  .fwd-tabs,.fwd-row{display:flex;align-items:center;gap:7px;min-width:0}
  .fwd-tabs{overflow-x:auto}
  .fwd-tool button,.fwd-chip{height:30px;padding:0 11px;border:1px solid var(--line2,#555);border-radius:7px;background:var(--surface-3,#222);cursor:pointer;white-space:nowrap;flex:none}
  .fwd-tool button:hover,.fwd-chip:hover{border-color:var(--warning,#e8b04a)}
  .fwd-tabs button{height:26px}
  .fwd-tool button[aria-pressed=true]{background:var(--warning,#e8b04a);border-color:var(--warning,#e8b04a);color:#14110a}
  .fwd-tool kbd{font:inherit;font-size:10.5px;opacity:.72;margin-left:6px;border:0;background:none;padding:0;color:inherit}
  .fwd-track{position:relative;height:58px;border-radius:8px;border:1px solid var(--line2,#555);background:var(--surface-0,#0b0d12);cursor:crosshair;touch-action:none;user-select:none}
  .fwd-track canvas{position:absolute;inset:0;width:100%;height:100%;border-radius:inherit}
  .fwd-track>i{position:absolute;top:0;bottom:0;pointer-events:none}
  .fwd-band{background:color-mix(in srgb,var(--warning,#e8b04a) 30%,transparent);border:solid var(--warning,#e8b04a);border-width:0 2px}
  .fwd-head{width:2px;margin-left:-1px;background:var(--fgb,#fff);box-shadow:0 0 6px #000}
  .fwd-tool .fwd-grip{position:absolute;top:-1px;bottom:-1px;height:auto;width:24px;margin-left:-12px;padding:0;border:0;background:none;cursor:ew-resize;touch-action:none}
  .fwd-grip::after{content:"";position:absolute;left:8px;top:15px;bottom:15px;width:8px;border-radius:4px;background:var(--warning,#e8b04a);box-shadow:0 0 0 2px #0009}
  .fwd-tool label{display:flex;align-items:center;gap:0;flex:none}
  .fwd-tool label button{border-radius:7px 0 0 7px}
  .fwd-tool input{width:68px;height:30px;padding:0 8px;border:1px solid var(--line2,#555);border-left:0;border-radius:0 7px 7px 0;background:var(--surface-0,#0b0d12);font-variant-numeric:tabular-nums}
  .fwd-len{min-width:44px;color:var(--dim,#aaa);font-variant-numeric:tabular-nums}
  .fwd-stills{display:flex;gap:7px;overflow-x:auto;min-width:0;flex:1}
  .fwd-stills .fwd-chip{position:relative}
  .fwd-chip{display:inline-flex;align-items:center;gap:7px;font:12px/1 var(--mono,ui-monospace,monospace);color:var(--fg,#ddd);font-variant-numeric:tabular-nums}
  .fwd-chip:has(canvas){padding-left:3px}
  .fwd-chip canvas{height:24px;width:auto;border-radius:4px;background:repeating-linear-gradient(135deg,#8884 0 4px,transparent 4px 8px)}
  .fwd-chip.on{border-color:var(--warning,#e8b04a);box-shadow:0 0 0 1px var(--warning,#e8b04a)}
  .fwd-said{display:flex;flex-wrap:wrap;gap:6px;margin:7px 0 0}
  .fwd-said .fwd-chip{padding:0 8px;font-size:11px}.fwd-said .fwd-chip:has(canvas){padding-left:3px}
  .fwd-ink{position:fixed;cursor:crosshair;touch-action:none;outline:2px solid var(--warning,#e8b04a);user-select:none}
  .fwd-ink.seen{cursor:default;pointer-events:none}
  .fwd-ink>b{position:absolute;left:8px;top:8px;padding:5px 9px;border-radius:6px;background:#000b;color:#fff;font:600 12px/1.3 var(--mono,ui-monospace,monospace);pointer-events:none}
  .fwd-box{position:absolute;border:3px solid var(--warning,#e8b04a);box-shadow:0 0 0 1px #000a,inset 0 0 0 1px #000a;border-radius:3px}
  .fwd-box button{position:absolute;right:-13px;top:-13px;width:26px;height:26px;border-radius:50%;border:0;background:var(--warning,#e8b04a);color:#14110a;font:700 15px/1 sans-serif;cursor:pointer;padding:0}
  .fwd-ink.seen button{display:none}
  @media (max-width:640px){
    .fwd-stage>#d-note.fwd-dock .dlg-body{grid-template:"tool" auto "list" minmax(0,70px) "text" 1fr "acts" auto/minmax(0,1fr)}
    .fwd-row{flex-wrap:wrap}.fwd-tool kbd,.fwd-stage .hintk,.fwd-stage #note-anchor{display:none}
  }`;
  var sheet = new CSSStyleSheet();
  sheet.replaceSync(CSS);
  document.adoptedStyleSheets = document.adoptedStyleSheets.concat(sheet);

  var now = null;                        // what is forward: { el, shade, stage, space, home, d, ... }
  var kept = new WeakMap();              // a range not yet submitted, by player, kept while the page is open
  var shapes = new WeakMap();            // the drawn shape of each player's sound, or null where it may not be read
  var still = matchMedia('(prefers-reduced-motion: reduce)');
  var EASE = 'cubic-bezier(.2,.85,.25,1)';

  function make(tag, props, kids) {
    var e = Object.assign(document.createElement(tag), props);
    (kids || []).forEach(function (k) { if (k) e.append(k); });
    return e;
  }
  function clamp(v, lo, hi) { return Math.max(lo, Math.min(hi, v)); }

  /* ---- times and the words a note carries them in ---- */
  function clock(t) {
    var c = Math.round(t * 100), h = Math.floor(c / 360000), m = Math.floor(c / 6000) % 60, s = (c % 6000) / 100;
    return (h ? h + ':' + String(m).padStart(2, '0') : m) + ':' + s.toFixed(2).padStart(5, '0');
  }
  function seconds(text) {
    var ok = /^\s*(?:(\d+):)?(?:(\d+):)?(\d+(?:\.\d*)?)\s*$/.exec(text);
    if (!ok) return null;
    return ok[2] !== undefined ? ok[1] * 3600 + ok[2] * 60 + +ok[3] : (ok[1] || 0) * 60 + +ok[3];
  }
  function write(name, range, stills) {
    var out = [name + (range ? ' ' + clock(range[0]) + '–' + clock(range[1]) : '')];
    stills.forEach(function (s) {
      out.push('still ' + clock(s.t) + (s.boxes.length ? ' box ' + s.boxes.map(function (b) {
        return b[0] + '%,' + b[1] + '% to ' + b[2] + '%,' + b[3] + '%';
      }).join(' and ') : ''));
    });
    return '[' + out.join('; ') + ']';
  }
  /* The same words read back, or null for a note that is only words. */
  function read(text) {
    var m = /^\[([^\]\n]+)\] ?([\s\S]*)$/.exec(text);
    if (!m) return null;
    var parts = m[1].split('; '), r = /^(.+?) ([\d:.]+)–([\d:.]+)$/.exec(parts[0]), stills = [];
    for (var i = 1; i < parts.length; i++) {
      var s = /^still ([\d:.]+)(?: box (.+))?$/.exec(parts[i]);
      if (!s || seconds(s[1]) === null) return null;
      stills.push({ t: seconds(s[1]), boxes: (s[2] ? s[2].split(' and ') : []).map(function (b) { return (b.match(/\d+(?:\.\d+)?/g) || []).map(Number); }) });
    }
    if (!r && !stills.length) return null;
    var range = r ? [seconds(r[2]), seconds(r[3])] : null;
    if (range && (range[0] === null || range[1] === null)) return null;
    return { name: r ? r[1] : parts[0], range: range, stills: stills, words: m[2] };
  }
  function namesOf(list) {
    var used = new Set();
    return list.map(function (m, i) {
      var src = m.currentSrc || m.src || (m.querySelector('source') || {}).src || '', name = '';
      if (/^(https?|file):/.test(src)) {
        name = new URL(src).pathname.split('/').pop();
        try { name = decodeURIComponent(name); } catch (e) { /* kept as it is spelled */ }
      }
      name = name.replace(/[\[\];\n]/g, '_') || m.tagName.toLowerCase() + (list.length > 1 ? ' ' + (i + 1) : '');
      var one = name, n = 2;
      while (used.has(one)) one = name + ' #' + n++;
      used.add(one);
      return one;
    });
  }

  /* ---- what comes forward ----
     A note on a heading is a note on its whole part of the page, and a table's row means nothing
     without its columns, so those bring the part and the table. */
  function wholeOf(el) {
    if (el.tagName === 'TR') return el.closest('table') || el;
    if (/^H[1-6]$/.test(el.tagName)) {
      var part = el.closest('section,article');
      if (part && part.querySelectorAll(el.tagName).length === 1) return part;
    }
    return el;
  }

  /* What an element's own attributes were, kept on the element so that a copy of the page can be put right too. */
  function aside(e, names) { e.setAttribute('data-fwd-was', JSON.stringify(names.map(function (n) { return [n, e.getAttribute(n)]; }))); }
  function restore(e) {
    JSON.parse(e.getAttribute('data-fwd-was')).forEach(function (a) {
      e.getAttribute(a[0]);   // Chromium writes the style attribute late; unread, removing it leaves an empty one
      if (a[1] === null) e.removeAttribute(a[0]); else e.setAttribute(a[0], a[1]);
    });
    e.removeAttribute('data-fwd-was');
  }

  function bring(d, target) {
    var el = wholeOf(target), host = el.closest('dialog[open]') || document.body, before = document.activeElement;
    var box = el.getBoundingClientRect(), css = getComputedStyle(el), w = el.offsetWidth, h = el.offsetHeight;
    if (!w || !h || el.contains(d)) return false;

    /* The browser dresses a popover as a small centred card. Its own look is written on it instead. */
    var keep = { color: css.color, backgroundColor: css.backgroundColor, padding: css.padding, overflow: css.overflow,
      borderStyle: css.borderStyle, borderWidth: css.borderWidth, borderColor: css.borderColor };
    var space = make('div', { className: 'fwd-space' });
    space.setAttribute('aria-hidden', 'true');
    Object.assign(space.style, { width: w + 'px', height: h + 'px', margin: css.margin, gridArea: css.gridArea, flex: '0 0 auto', boxSizing: 'border-box', visibility: 'hidden' });
    if (/absolute|fixed/.test(css.position)) Object.assign(space.style, { position: css.position, left: css.left, top: css.top });

    var s = now = { d: d, el: el, w: w, h: h, before: before, space: space, media: [], overflow: css.overflow,
      shade: make('div', { className: 'fwd-shade', popover: 'manual' }), stage: make('div', { className: 'fwd-stage', popover: 'manual' }),
      home: document.createComment('fwd-home'), shut: false };
    s.media = [el].concat(Array.from(el.querySelectorAll('video,audio'))).filter(function (m) { return /^(VIDEO|AUDIO)$/.test(m.tagName); });
    s.names = namesOf(s.media);
    s.playing = s.media.filter(function (m) { return !m.paused; });
    s.quit = new AbortController();

    var own = el.style.height;
    aside(el, ['style', 'popover']); aside(d, ['style']);
    el.setAttribute('data-fwd-el', '');
    if (el !== target && target.tagName === 'TR') target.setAttribute('data-fwd-row', '');
    el.after(space);
    Object.assign(el.style, keep, { position: 'fixed', inset: 'auto', left: '0', top: '0', margin: '0', boxSizing: 'border-box', width: w + 'px', height: h + 'px',
      maxWidth: 'none', maxHeight: 'none', minWidth: '0', minHeight: '0', transformOrigin: '0 0', transition: 'none', animation: 'none', translate: 'none', scale: 'none', rotate: 'none' });

    d.before(s.home);
    s.stage.append(d);
    host.append(s.shade, s.stage);
    el.popover = 'manual';
    s.shade.showPopover(); el.showPopover(); s.stage.showPopover();
    d.show();
    /* Everything behind is out of reach as well as out of focus. */
    for (var at = el; at !== host && at.parentElement; at = at.parentElement)
      Array.from(at.parentElement.children).forEach(function (k) {
        if (k !== at && k !== s.shade && k !== s.stage && k !== space && !k.inert && k instanceof HTMLElement && !/^(SCRIPT|STYLE)$/.test(k.tagName)) { k.inert = true; k.setAttribute('data-fwd-inert', ''); }
      });

    s.list = document.getElementById('note-list');
    s.text = document.getElementById('note-text');
    if (s.media.length) timeline(s);
    place(s);
    if (target !== el && target.tagName === 'TR') target.scrollIntoView({ block: 'nearest' });
    dress(s);
    s.seen = new MutationObserver(function () { dress(s, true); });
    s.seen.observe(s.list, { childList: true });
    s.text.focus({ preventScroll: true });
    /* A video finds its true shape, or a drawer inside is opened: measure again, and make room. */
    function natural() {
      var was = el.style.height;
      el.style.height = own;
      var tall = el.offsetHeight;
      el.style.height = was;
      return tall;
    }
    var tallWas = natural();
    s.grown = new ResizeObserver(function () {
      if (now !== s || s.shut) return;
      var tall = natural(), by = tall - tallWas;
      if (Math.abs(by) < 2) return;
      tallWas = tall; s.h += by; space.style.height = s.h + 'px'; place(s);
    });
    Array.from(el.children).concat(s.media).forEach(function (k) { if (k !== el) s.grown.observe(k); });

    /* It flies up from where it was; the notes zip open out of the edge they share with it. */
    s.shade.animate([{ opacity: 0 }, {}], { duration: still.matches ? 0 : 300, easing: 'ease-out' });
    if (!still.matches) {
      el.animate([{ transform: 'translate(' + box.left + 'px,' + box.top + 'px) scale(' + box.width / w + ')', height: h + 'px' }, {}], { duration: 400, easing: EASE });
      d.animate(zip(s), { duration: 300, delay: 170, easing: EASE, fill: 'backwards' });
    }
    (function tick() { if (now === s) { if (s.tick) s.tick(); requestAnimationFrame(tick); } })();
    return true;
  }
  function zip(s) {
    return s.side ? [{ clipPath: 'inset(-60px 100% -60px 0)', transform: 'translateX(-26px)' }, { clipPath: 'inset(-60px)', transform: 'none' }]
      : [{ clipPath: 'inset(0 -60px 100% -60px)', transform: 'translateY(-26px)' }, { clipPath: 'inset(-60px)', transform: 'none' }];
  }

  /* As large as the window allows. Words never shrink to fit: a long passage keeps its size and
     scrolls. The notes go below or beside, whichever leaves the thing itself bigger, and take
     all their room at once, so nothing moves while you type. Sound and video always have them
     below, because a timeline needs the width. */
  function place(s) {
    var W = innerWidth, H = innerHeight, m = W < 700 ? 10 : 18, gap = 10, d = s.d, n = s.media.length;
    var picture = s.el.matches('figure,img,svg,canvas,video,audio');
    var dockH = Math.min(H * .62, n ? (n > 1 ? 350 : 316) : W < 640 ? 300 : 222), sideW = clamp(W * .3, 320, 440);
    function fit(side) {
      var aw = W - 2 * m - (side ? sideW + gap : 0), ah = H - 2 * m - (side ? 0 : dockH + gap);
      var k = Math.min(aw / s.w, ah / s.h, picture ? 4 : 2);
      if (!picture) k = Math.max(k, Math.min(1, aw / s.w));
      var tall = Math.min(s.h, ah / k);
      return { side: side, k: k, tall: tall, worth: k * tall / s.h };
    }
    var f = fit(false), beside = W >= 900 && !n && fit(true);
    if (beside && beside.worth > f.worth && (picture || beside.k >= 1)) f = beside;
    s.side = f.side;
    d.classList.toggle('fwd-side', f.side); d.classList.toggle('fwd-dock', !f.side);
    var ew = s.w * f.k, eh = f.tall * f.k, dw, dh, x, y;
    if (f.side) { dw = sideW; dh = clamp(eh, Math.min(380, H - 2 * m), H - 2 * m); }
    else { dw = clamp(ew, Math.min(960, W - 2 * m), W - 2 * m); dh = dockH; }
    if (f.side) { x = (W - ew - gap - dw) / 2; y = (H - Math.max(eh, dh)) / 2; }
    else { x = (W - ew) / 2; y = (H - eh - gap - dh) / 2; }
    s.el.style.height = f.tall + 'px';
    s.el.style.overflow = f.tall < s.h - 1 ? 'auto' : s.overflow;
    s.el.style.transform = 'translate(' + x + 'px,' + y + 'px) scale(' + f.k + ')';
    Object.assign(d.style, { width: dw + 'px', height: dh + 'px', left: (f.side ? x + ew + gap : (W - dw) / 2) + 'px', top: (f.side ? y : y + eh + gap) + 'px' });
  }

  function back(s) {
    if (now !== s) return;
    now = null;
    s.seen.disconnect(); s.grown.disconnect();
    s.quit.abort();
    if (s.hidden) { s.hidden.removeAttribute('src'); s.hidden.load(); }
    /* What was playing before the note was opened, and still is, plays on. */
    s.media.forEach(function (m) { if (s.playing.indexOf(m) < 0) m.pause(); });
    (s.undo || []).forEach(function (f) { f(); });
    (s.going || []).forEach(function (a) { a.cancel(); });
    [s.el, s.d].forEach(function (e) { e.getAnimations().forEach(function (a) { if (!a.animationName && !a.transitionProperty) a.cancel(); }); });
    tidy(document);
    if (s.d.open) s.d.close();
    if (s.before && s.before.isConnected) s.before.focus({ preventScroll: true });
  }
  /* Every trace taken out of a document: this one on closing, or a copy of it made while open. */
  function tidy(doc) {
    doc.querySelectorAll('[data-fwd-el]').forEach(function (el) {
      if (doc === document && el.matches(':popover-open')) el.hidePopover();
      restore(el);
      el.removeAttribute('data-fwd-el');
    });
    doc.querySelectorAll('[data-fwd-row]').forEach(function (e) { e.removeAttribute('data-fwd-row'); });
    freed(doc);
    var d = doc.getElementById('d-note');
    if (d && d.hasAttribute('data-fwd-was')) {
      d.querySelectorAll('.fwd-tool').forEach(function (e) { e.remove(); });
      d.classList.remove('fwd-dock', 'fwd-side');
      if (!d.getAttribute('class')) d.removeAttribute('class');
      restore(d);
      var walk = doc.createTreeWalker(doc.documentElement, NodeFilter.SHOW_COMMENT), c;
      while ((c = walk.nextNode())) if (c.data === 'fwd-home') { c.replaceWith(d); break; }
    }
    doc.querySelectorAll('.fwd-shade,.fwd-stage,.fwd-space').forEach(function (e) { e.remove(); });
  }

  function freed(doc) {
    doc.querySelectorAll('[data-fwd-inert]').forEach(function (e) { e.removeAttribute('inert'); e.removeAttribute('data-fwd-inert'); });
  }

  function shut() {
    var s = now;
    if (!s || s.shut) return;
    s.shut = true;
    /* The page is the reader's again at once: a press on the next note need not wait for this one. */
    s.shade.style.pointerEvents = s.d.style.pointerEvents = 'none';
    freed(document);
    var r = s.space.getBoundingClientRect(), slow = still.matches ? 0 : 1;
    /* Kept, and let go by name in back(). A finished animation that nothing holds can be cleared from memory while
       what it did stays: getAnimations() no longer finds it, and the note box stays clipped away until the page reloads. */
    s.going = [s.d.animate(zip(s).reverse(), { duration: 170 * slow, easing: 'ease-in', fill: 'forwards' }),
      s.shade.animate([{}, { opacity: 0 }], { duration: 270 * slow, delay: 60 * slow, easing: 'ease-in', fill: 'forwards' }),
      s.el.animate([{}, { transform: 'translate(' + r.left + 'px,' + r.top + 'px) scale(' + (r.width / s.w || 1) + ')', height: s.h + 'px' }], { duration: 270 * slow, delay: 60 * slow, easing: EASE, fill: 'forwards' })];
    s.going[2].finished.catch(function () {}).then(function () { back(s); });
  }

  /* ---- sound and video ---- */
  function timeline(s) {
    var m, sel, tabs = s.media.length > 1 ? make('div', { className: 'fwd-tabs' }) : null;
    var wave = make('canvas'), band = make('i', { className: 'fwd-band' }), head = make('i', { className: 'fwd-head' });
    var grips = [grip(0, 'Start of the range'), grip(1, 'End of the range')];
    var track = make('div', { className: 'fwd-track', title: 'Drag to choose a range. Click to go there.' }, [wave, band, head].concat(grips));
    var play = key('', 'P'), from = make('input', { ariaLabel: 'Start of the range' }), to = make('input', { ariaLabel: 'End of the range' });
    var setIn = key('start', 'I'), setOut = key('end', 'O'), len = make('span', { className: 'fwd-len' }), none = make('button', { type: 'button', textContent: '×', title: 'No range' });
    var snap = key('still', 'S'), stills = make('div', { className: 'fwd-stills' }), ink = null, loop = false, mine = false;
    s.tool = make('div', { className: 'fwd-tool' }, [tabs, track, make('div', { className: 'fwd-row' },
      [play, make('label', {}, [setIn, from]), make('label', {}, [setOut, to]), len, none, snap, stills])]);
    s.d.querySelector('.dlg-body').prepend(s.tool);
    /* The words keep the keyboard while the mouse works the timeline. */
    s.tool.addEventListener('mousedown', function (e) { if (!e.target.closest('input,.fwd-grip')) e.preventDefault(); });
    setIn.title = 'The range starts where it is playing now'; setOut.title = 'The range ends where it is playing now';
    snap.title = 'Keep this frame, and draw on it';

    function key(word, letter) {
      return make('button', { type: 'button' }, [make('span', { textContent: word }), make('kbd', { textContent: 'Alt ' + letter })]);
    }
    function long(one) { var d = (one || m).duration; return isFinite(d) && d > 0 ? d : null; }   // null until the file says
    /* What would be saved now. Started and not yet ended, it runs to where the sound is. */
    function range() { return rangeOf(m); }
    function rangeOf(one) {
      var k = kept.get(one), all = long(one);
      if (!k || k.a === null || !all) return null;
      return [k.a, Math.min(k.b !== null ? k.b : one.currentTime > k.a + .01 ? one.currentTime : all, all)];
    }
    function seek(t) { mine = true; m.currentTime = clamp(t, 0, long() || 0); }
    function setRange(a, b) { sel.a = a === null ? null : clamp(a, 0, long()); sel.b = b === null ? null : clamp(b, 0, long()); }

    function use(next) {
      if (m && m !== next) m.pause();
      m = next; loop = false; sketch(null);
      if (!kept.has(m)) kept.set(m, { a: null, b: null, stills: [] });
      sel = kept.get(m);
      if (m.preload === 'none') { m.preload = 'metadata'; s.undo.push(function () { next.preload = 'none'; }); }
      if (s.el.style.overflow === 'auto') m.scrollIntoView({ block: 'nearest' });
      snap.hidden = stills.hidden = m.tagName !== 'VIDEO';
      if (tabs) Array.from(tabs.children).forEach(function (b, i) { b.setAttribute('aria-pressed', s.media[i] === m); });
      chips();
      drawWave(m, wave, s.quit.signal, function () { return now === s && m === next; });
    }
    if (tabs) s.media.forEach(function (one, i) { tabs.append(make('button', { type: 'button', textContent: s.names[i], onclick: function () { use(one); } })); });

    s.undo = [];
    function hear(one, what, f) { one.addEventListener(what, f); s.undo.push(function () { one.removeEventListener(what, f); }); }
    s.media.forEach(function (one) {
      hear(one, 'play', function () { if (one !== m) use(one); sketch(null); });
      hear(one, 'pause', function () { if (!one.ended) loop = false; });
      hear(one, 'seeking', function () { if (!mine && one === m) { sketch(null); loop = false; } });
      hear(one, 'seeked', function () { mine = false; });
    });

    function toggle() {
      if (!m.paused) { m.pause(); return; }
      var r = range();
      loop = !!r;
      if (r && (m.currentTime < r[0] - .02 || m.currentTime >= r[1] - .02)) seek(r[0]);
      if (r && sel.b === null) sel.b = r[1];
      m.play().catch(function () { loop = false; });
    }
    function begin() { var t = m.currentTime; setRange(t, sel.b !== null && sel.b > t ? sel.b : null); }
    function end() { var t = m.currentTime; setRange(sel.a !== null && sel.a < t ? sel.a : 0, t); if (!m.paused) { loop = true; } }
    play.onclick = toggle; setIn.onclick = begin; setOut.onclick = end;
    none.onclick = function () { setRange(null, null); loop = false; };
    from.onchange = function () { var t = seconds(from.value); if (t !== null && long()) { setRange(t, sel.b !== null && sel.b > t ? sel.b : null); seek(t); } from.blur(); };
    to.onchange = function () { var t = seconds(to.value); if (t !== null && t > 0 && long()) { setRange(sel.a !== null && sel.a < t ? sel.a : 0, t); } to.blur(); };
    from.onkeydown = to.onkeydown = function (e) { if (e.key === 'Enter') { e.preventDefault(); e.target.blur(); } };

    function timeAt(e) { var r = track.getBoundingClientRect(); return clamp((e.clientX - r.left) / r.width, 0, 1) * long(); }
    function drag(e, move, up) {
      var t = e.target, id = e.pointerId;
      t.setPointerCapture(id);
      function go(ev) { if (ev.pointerId === id) move(ev); }
      function done(ev) { if (ev.pointerId !== id) return; t.removeEventListener('pointermove', go); t.removeEventListener('pointerup', done); t.removeEventListener('pointercancel', done); if (up) up(ev); }
      t.addEventListener('pointermove', go); t.addEventListener('pointerup', done); t.addEventListener('pointercancel', done);
    }
    track.addEventListener('pointerdown', function (e) {
      if (e.button || !long() || e.target.closest('.fwd-grip')) return;
      var x = e.clientX, t = timeAt(e), moved = false;
      sketch(null);
      drag(e, function (ev) {
        if (!moved && Math.abs(ev.clientX - x) < 4) return;
        if (!moved) { moved = true; m.pause(); }
        var u = timeAt(ev); setRange(Math.min(t, u), Math.max(t, u)); if (!m.seeking) seek(u);
      }, function () { if (!moved) seek(t); else if (sel.a !== null) seek(sel.a); });
    });
    function grip(which, name) {
      var g = make('button', { type: 'button', className: 'fwd-grip', ariaLabel: name, title: name + '. Arrow keys move it by a tenth of a second, with Shift by a hundredth.' });
      function to(t) { var r = range(); if (!r) return; if (which) setRange(r[0], Math.max(t, r[0] + .01)); else setRange(Math.min(t, r[1] - .01), r[1]); if (!m.seeking) seek(which ? sel.b : sel.a); }
      g.addEventListener('pointerdown', function (e) { if (e.button) return; m.pause(); sketch(null); drag(e, function (ev) { to(timeAt(ev)); }, function () { seek(which ? sel.b : sel.a); }); });
      g.addEventListener('keydown', function (e) {
        var way = { ArrowLeft: -1, ArrowRight: 1 }[e.key], r = range();
        if (!way || !r || e.altKey) return;
        e.preventDefault(); m.pause(); to(r[which] + way * (e.shiftKey ? .01 : .1));
      });
      return g;
    }

    /* ---- stills: a frame, and boxes drawn on it ---- */
    function keepFrame() {
      if (m.tagName !== 'VIDEO' || !long() || !m.videoWidth) return;
      m.pause();
      /* Seek to the time as it will be written, so the frame on screen is the frame the note names. */
      var v = m, one = { t: Math.round(v.currentTime * 100) / 100, boxes: [] };
      v.addEventListener('seeked', function () { shot(v, one); }, { once: true });
      sel.stills.push(one); chips(); seek(one.t); sketch(one);
    }
    snap.onclick = keepFrame;
    /* Its picture, from the player while that still shows the frame, and from a second one when it has moved on. */
    function shot(v, one) {
      if (!one.pic) return;
      if (Math.abs(v.currentTime - one.t) < .005 && !v.seeking) picture(v, one.pic, one.boxes); else retake(s, v, one, one.pic);
    }
    function chips() {
      stills.replaceChildren.apply(stills, sel.stills.map(function (one) {
        one.pic = one.pic || make('canvas', { width: 160, height: 90 });
        var chip = make('span', { className: 'fwd-chip' + (ink && ink.one === one ? ' on' : ''), title: 'Show this frame' }, [one.pic, clock(one.t)]);
        chip.onclick = function () { m.pause(); seek(one.t); sketch(one); };
        var x = make('button', { type: 'button', textContent: '×', title: 'Drop this still' });
        x.style.cssText = 'height:22px;padding:0 6px;border:0;background:none';
        x.onclick = function (e) { e.stopPropagation(); sel.stills.splice(sel.stills.indexOf(one), 1); sketch(null); };
        chip.append(x);
        return chip;
      }));
    }
    function sketch(one, seen) {
      var v = m;
      if (ink) { ink.pad.remove(); ink = null; }
      if (one) {
        ink = { one: one, pad: make('div', { className: 'fwd-ink' + (seen ? ' seen' : '') }, [make('b', { textContent: clock(one.t) + (seen ? '' : ' · drag a box around what you mean') })]) };
        one.boxes.forEach(boxed);
        if (!seen) ink.pad.addEventListener('pointerdown', function (e) {
          if (e.button || e.target !== ink.pad) return;
          e.preventDefault();
          var r = ink.pad.getBoundingClientRect(), a = spot(e), b = [a[0], a[1], a[0], a[1]], drawn = boxed(b);
          function spot(ev) { return [clamp((ev.clientX - r.left) / r.width * 100, 0, 100), clamp((ev.clientY - r.top) / r.height * 100, 0, 100)]; }
          drag(e, function (ev) {
            var p = spot(ev);
            [Math.min(a[0], p[0]), Math.min(a[1], p[1]), Math.max(a[0], p[0]), Math.max(a[1], p[1])].forEach(function (v, i) { b[i] = Math.round(v); });
            lay(drawn, b);
          }, function () {
            if (b[2] - b[0] < 1 || b[3] - b[1] < 1) { drawn.remove(); return; }
            one.boxes.push(b); shot(v, one);
          });
        });
        s.stage.prepend(ink.pad);
      }
      if (sel) chips();
    }
    function boxed(b) {
      var e = make('div', { className: 'fwd-box' }, [make('button', { type: 'button', textContent: '×', title: 'Take this box off' })]), one = ink.one, v = m;
      e.firstChild.onclick = function () { one.boxes.splice(one.boxes.indexOf(b), 1); e.remove(); shot(v, one); };
      lay(e, b); ink.pad.append(e);
      return e;
    }
    function lay(e, b) { Object.assign(e.style, { left: b[0] + '%', top: b[1] + '%', width: b[2] - b[0] + '%', height: b[3] - b[1] + '%' }); }
    /* Where the frame itself is inside the player: its border, its bars and its place in them left out. */
    function frameAt() {
      var r = m.getBoundingClientRect(), css = getComputedStyle(m), fit = css.objectFit, k = r.width / m.offsetWidth;
      var pl = parseFloat(css.paddingLeft), pt = parseFloat(css.paddingTop);
      var W = (m.clientWidth - pl - parseFloat(css.paddingRight)) * k, H = (m.clientHeight - pt - parseFloat(css.paddingBottom)) * k;
      var kx = W / m.videoWidth, ky = H / m.videoHeight, whole = Math.min(kx, ky);
      if (fit !== 'fill') kx = ky = fit === 'cover' ? Math.max(kx, ky) : fit === 'none' ? k : fit === 'scale-down' ? Math.min(k, whole) : whole;
      var w = m.videoWidth * kx, h = m.videoHeight * ky, spot = css.objectPosition.match(/calc\([^)]*\)|\S+/g);
      /* "50%", "12px" or "calc(100% - 12px)": a part of the room left over, and a length. */
      function along(text, room) {
        return (text.match(/-?\s*[\d.]+(%|px)/g) || []).reduce(function (sum, v) { var n = parseFloat(v.replace(/\s/g, '')); return sum + (/%/.test(v) ? n / 100 * room : n * k); }, 0);
      }
      return [r.left + (m.clientLeft + pl) * k + along(spot[0], W - w), r.top + (m.clientTop + pt) * k + along(spot[1], H - h), w, h];
    }

    s.tick = function () {
      var all = long(), r = range(), t = m.currentTime;
      if (loop && r && (m.ended || t >= r[1] - .005 || t < r[0] - .05) && !m.seeking) { seek(r[0]); if (m.paused) m.play().catch(function () {}); }
      head.style.left = all ? t / all * 100 + '%' : '0';
      band.hidden = !r; grips[0].hidden = grips[1].hidden = none.hidden = !r;
      if (r) {
        band.style.left = r[0] / all * 100 + '%'; band.style.width = (r[1] - r[0]) / all * 100 + '%';
        grips[0].style.left = r[0] / all * 100 + '%'; grips[1].style.left = r[1] / all * 100 + '%';
      }
      put(from, 'value', r ? clock(r[0]) : ''); put(to, 'value', r ? clock(r[1]) : '');
      put(len, 'textContent', r ? (r[1] - r[0]).toFixed(2) + ' s' : all ? 'of ' + clock(all) : '');
      put(play.firstChild, 'textContent', !m.paused ? 'pause' : r ? 'play range' : 'play');
      if (ink) { var f = frameAt(); Object.assign(ink.pad.style, { left: f[0] + 'px', top: f[1] + 'px', width: f[2] + 'px', height: f[3] + 'px' }); }
    };
    function put(e, what, v) { if (e !== document.activeElement && e[what] !== v) e[what] = v; }

    s.keys = { p: toggle, i: begin, o: end, s: keepFrame };
    s.sketching = function () { return !!ink && (sketch(null), true); };
    /* A submitted note says what was chosen, in words, before the reader's own. */
    s.pack = function () {
      var out = s.media.map(function (one, i) {
        var k = kept.get(one), r = rangeOf(one);
        return r || (k && k.stills.length) ? write(s.names[i], r, k.stills) : '';
      }).filter(Boolean);
      s.media.forEach(function (one) { kept.delete(one); });
      use(m);
      return out;
    };
    s.show = function (said, at) {
      var i = s.names.indexOf(said.name);
      if (i < 0) return;
      if (s.media[i] !== m) use(s.media[i]);
      if (at) { m.pause(); seek(at.t); sketch(at, true); return; }
      m.pause(); sketch(null); setRange(said.range[0], said.range[1]); toggle();
    };
    s.of = function (name) { return s.media[s.names.indexOf(name)]; };
    use(s.media.find(function (one) { return !one.paused; }) || s.media.find(function (one) { return one.currentTime > 0; }) || s.media[0]);
  }

  /* The shape of the sound, where the page may read the file. Where it may not (a page opened
     straight from the disk), the track stays plain: never a flat line, which would say silence. */
  async function drawWave(m, canvas, quit, current) {
    if (canvas.of === m) return;
    canvas.of = m;
    canvas.width = canvas.width;                       // wiped
    canvas.removeAttribute('data-drawn');
    if (!shapes.has(m)) {                              // worked out once a visit, unless closing cut it short
      var forget = function () { shapes.delete(m); }, shape = shapeOf(m, quit);
      shapes.set(m, shape);
      quit.addEventListener('abort', forget);
      shape.then(function () { quit.removeEventListener('abort', forget); });
    }
    var tall = await shapes.get(m);
    if (!tall || !current()) return;
    canvas.width = 1000; canvas.height = 100;
    var g = canvas.getContext('2d');
    g.fillStyle = getComputedStyle(canvas).color; g.globalAlpha = .62;
    tall.forEach(function (v, x) { var h = Math.max(1, v * 92); g.fillRect(x, 50 - h / 2, 1, h); });
    canvas.setAttribute('data-drawn', '');
  }
  async function shapeOf(m, quit) {
    try {
      var got = await fetch(m.currentSrc || m.src || (m.querySelector('source') || {}).src, { signal: quit });
      if (!got.ok) return null;
      var from = got.body.getReader(), parts = [], size = 0, part;
      while (!(part = await from.read()).done) {       // counted as it comes: a server need not say how long a file is
        size += part.value.length;
        if (size > 150e6) { from.cancel(); return null; }
        parts.push(part.value);
      }
      var sound = await new OfflineAudioContext(1, 1, 8000).decodeAudioData(await new Blob(parts).arrayBuffer());
      var all = sound.getChannelData(0), n = 1000, top = 0, tall = new Float32Array(n);
      for (var i = 0; i < all.length; i++) { var v = Math.abs(all[i]), b = Math.floor(i / all.length * n); if (v > tall[b]) tall[b] = v; if (v > top) top = v; }
      if (!top) return null;
      for (b = 0; b < n; b++) tall[b] /= top;
      return tall;
    } catch (e) { return null; }
  }

  function picture(video, canvas, boxes) {
    if (!canvas || !video.videoWidth) return;
    var w = canvas.width = 240, h = canvas.height = Math.round(240 * video.videoHeight / video.videoWidth), g = canvas.getContext('2d');
    g.drawImage(video, 0, 0, w, h);
    g.lineWidth = 6; g.strokeStyle = '#e8b04a';
    boxes.forEach(function (b) { g.strokeRect(b[0] / 100 * w, b[1] / 100 * h, (b[2] - b[0]) / 100 * w, (b[3] - b[1]) / 100 * h); });
  }
  /* A saved still is a time, so its picture is taken again, from a second player nobody sees. */
  function retake(s, video, one, canvas) {
    s.queue = (s.queue || Promise.resolve()).then(function () {
      if (now !== s) return;
      var v = s.hidden = s.hidden && s.hidden.from === video ? s.hidden : Object.assign(make('video', { muted: true, preload: 'auto', src: video.currentSrc || video.src }), { from: video });
      return new Promise(function (done) {
        var late = setTimeout(done, 6000);
        function shoot() { v.addEventListener('seeked', function () { picture(v, canvas, one.boxes); clearTimeout(late); done(); }, { once: true }); v.currentTime = one.t; }
        if (v.readyState >= 2) shoot(); else { v.addEventListener('loadeddata', shoot, { once: true }); v.addEventListener('error', done, { once: true }); }
      });
    });
  }

  /* Saved notes show their range and stills as buttons that play them. */
  function dress(s, added) {
    if (now !== s) return;
    var rows = Array.from(s.list.children);
    if (s.media.length) rows.forEach(function (li) {
      var words = li.lastChild;
      if (!words || words.nodeType !== 3 || li.querySelector('.fwd-said')) return;
      var rest = words.data, said, line = make('div', { className: 'fwd-said' });
      while ((said = read(rest)) && s.of(said.name)) {
        rest = said.words;
        (function (said) {
          if (said.range) line.append(make('button', { type: 'button', className: 'fwd-chip', title: 'Play this range of ' + said.name, textContent: '▶ ' + clock(said.range[0]) + '–' + clock(said.range[1]), onclick: function () { s.show(said); } }));
          said.stills.forEach(function (one) {
            var pic = make('canvas', { width: 160, height: 90 });
            line.append(make('button', { type: 'button', className: 'fwd-chip', title: 'Show this frame', onclick: function () { s.show(said, one); } }, [pic, clock(one.t)]));
            retake(s, s.of(said.name), one, pic);
          });
        })(said);
      }
      if (line.children.length) { words.data = rest; words.after(line); }
    });
    var last = rows[rows.length - 1];
    if (added && last && rows.length > (s.count || 0)) {
      last.scrollIntoView({ block: 'nearest' });
      if (!still.matches) last.animate([{ clipPath: 'inset(0 100% 0 0)', transform: 'translateX(-40px)' }, { clipPath: 'inset(0)', transform: 'none' }], { duration: 260, easing: EASE });
    }
    s.count = rows.length;
  }

  /* ---- wiring: before the page's own handlers, so a submitted note is already whole ---- */
  function packed() {
    if (!now || !now.pack) return;
    var head = now.pack();
    if (head.length) now.text.value = (head.join(' ') + ' ' + now.text.value.trim()).trim();
  }
  addEventListener('click', function (e) {
    if (!now || !e.target.closest) return;
    if (now.shut) { if (e.target.closest('.note-btn')) back(now); return; }
    if (e.target === now.shade || e.target.closest('#d-note [data-close]')) { e.preventDefault(); e.stopImmediatePropagation(); shut(); }
    else if (e.target.closest('#d-note [data-note-action="add"]')) packed();
  }, true);
  addEventListener('keydown', function (e) {
    if (!now) return;
    if (e.key === 'Escape' && !document.fullscreenElement) { e.preventDefault(); e.stopImmediatePropagation(); if (!(now.sketching && now.sketching())) shut(); }
    else if (e.key === 'Enter' && (e.ctrlKey || e.metaKey) && e.target === now.text) packed();
    else if (e.altKey && !e.ctrlKey && !e.metaKey && now.keys && /^Key[PIOS]$/.test(e.code)) { e.preventDefault(); e.stopImmediatePropagation(); if (!e.repeat) now.keys[e.code[3].toLowerCase()](); }
  }, true);
  /* The page behind holds still; a wheel anywhere scrolls what came forward. */
  addEventListener('wheel', function (e) {
    if (!now || e.ctrlKey) return;
    for (var n = e.target; n && n !== document.body && n.nodeType === 1; n = n.parentElement) {
      if (n === now.space) break;
      if (n.scrollHeight > n.clientHeight + 1 && /auto|scroll/.test(getComputedStyle(n).overflowY)) return;
      if (n === now.el || n === now.stage) break;
    }
    e.preventDefault();
    now.el.scrollTop += e.deltaY;
  }, { capture: true, passive: false });
  addEventListener('resize', function () { if (now && !now.shut) place(now); });

  function init() {
    var d = document.getElementById('d-note');
    if (!d || !document.getElementById('note-text') || !document.getElementById('note-list')) return;
    new MutationObserver(function () {
      if (now) { if (!d.open && !now.shut) back(now); return; }
      if (!d.open) return;
      var id = (document.getElementById('note-anchor').textContent || '').slice(1);
      var el = id && document.querySelector('[data-nid="' + CSS_escape(id) + '"]');
      if (!el) return;
      d.close();                                       // it was opened over the page; it opens again beside its subject
      if (!bring(d, el)) d.showModal();
    }).observe(d, { attributes: true, attributeFilter: ['open'] });
    /* A copy of the page taken while something is forward is a copy of the page at rest. */
    document.addEventListener('decision-brief:snapshot', function (e) {
      if (!e.detail || !e.detail.html) return;
      var doc = new DOMParser().parseFromString(e.detail.html, 'text/html');
      tidy(doc);
      doc.documentElement.removeAttribute('data-fwd');
      e.detail.html = '<!DOCTYPE html>\n' + doc.documentElement.outerHTML;
    });
  }
  function CSS_escape(s) { return window.CSS.escape(s); }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', init);
  else init();
})();
