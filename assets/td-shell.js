/* ==========================================================================
   The vanilla Terminal Delight shell — behaviour. See docs.css for the
   look. Nothing here is needed to read a page: with scripting off the page is
   glass or paper by the reader's OS setting, the registers still swap (they
   are radios), and every link still goes where it says.

   The mode is set before first paint by the small inline boot script each
   page carries in <head>; this file only wires the controls afterwards.
   ========================================================================== */
(function () {
  'use strict';

  var KEY = 'td-shell';
  var root = document.documentElement;
  var tube = document.getElementById('tube');
  var REDUCED = matchMedia('(prefers-reduced-motion: reduce)').matches;

  function prefs() { try { return JSON.parse(localStorage.getItem(KEY)) || {}; } catch (e) { return {}; } }
  function save(k, v) { var p = prefs(); p[k] = v; try { localStorage.setItem(KEY, JSON.stringify(p)); } catch (e) {} }

  /* ---------------------------------------------------- mode + texture */

  function syncControls() {
    document.querySelectorAll('[data-td-toggle="crt"]').forEach(function (b) {
      var on = root.dataset.crt === 'on';
      b.setAttribute('aria-pressed', on ? 'true' : 'false');
      b.title = root.dataset.theme === 'paper'
        ? (on ? 'Green-bar paper: on' : 'Green-bar paper: off')
        : (on ? 'CRT glass: on' : 'CRT glass: off');
    });
    document.querySelectorAll('[data-td-toggle="theme"]').forEach(function (b) {
      b.title = root.dataset.theme === 'paper' ? 'Switch to glass (dark)' : 'Switch to paper (light)';
    });
  }

  document.addEventListener('click', function (e) {
    var t = e.target.closest('[data-td-toggle]');
    if (!t) return;
    if (t.dataset.tdToggle === 'theme') {
      root.dataset.theme = root.dataset.theme === 'paper' ? 'glass' : 'paper';
      save('theme', root.dataset.theme);
    } else if (t.dataset.tdToggle === 'crt') {
      root.dataset.crt = root.dataset.crt === 'on' ? 'off' : 'on';
      save('crt', root.dataset.crt);
    }
    syncControls();
    glass();
  });

  /* ------------------------------------------------------------- glass
     Warp the glass, never the text.

     The first version bent the page itself with an SVG feDisplacementMap,
     and at the curve Parker wanted it demolished the text: Chrome samples
     that filter nearest-pixel at screen resolution, so every glyph, rule and
     card border breaks wherever the displacement crosses a whole pixel.
     Laying the page out at twice the size and scaling it back does not help
     — the filter is still computed at screen size (tested 2026-09-25).
     curved-glass-web had already written the rule down: "Warp the GLASS,
     never the live text... the eye reads CRT mostly from scanlines +
     vignette + shadow mask" (docs/LESSONS.md).

     So the page under the tube stays flat, and the glass on top of it is
     bent through the same barrel: scanlines that bow along the curve, a
     cushion-shaped screen edge with rounded corners, and a shadow inside the
     rim. It is drawn once per size into one canvas, costs nothing to scroll,
     and resamples no text. */

  /* 0.26 was the first cut; Parker asked for half as much again. */
  var CURVE = 0.39;
  var SCAN_PERIOD = 4;       // CSS px between scanlines, as the flat overlay had
  var RIM = 22;              // CSS px of shadow inside the curved edge
  var drawn = '';

  function glassCanvas() {
    var fx = document.getElementById('td-fx');
    if (!fx) return null;
    var cv = fx.querySelector('canvas.glass');
    if (!cv) {
      cv = document.createElement('canvas');
      cv.className = 'glass';
      cv.setAttribute('aria-hidden', 'true');
      fx.insertBefore(cv, fx.firstChild);
      fx.classList.add('curved');
    }
    return cv;
  }

  function drawGlass(cv, W, H) {
    var dpr = Math.min(window.devicePixelRatio || 1, 2);
    var w = Math.max(2, Math.round(W * dpr)), h = Math.max(2, Math.round(H * dpr));
    cv.width = w; cv.height = h;
    var c = cv.getContext('2d'), img = c.createImageData(w, h), d = img.data;
    var k1 = CURVE * 0.6, k2 = CURVE * 0.25;
    var period = SCAN_PERIOD * dpr, rim = RIM * dpr;
    for (var y = 0; y < h; y++) {
      var ny = y / h - 0.5;
      for (var x = 0; x < w; x++) {
        var nx = x / w - 0.5, r2 = nx * nx + ny * ny, f = 1 + k1 * r2 + k2 * r2 * r2;
        /* where this screen pixel would sample from under the barrel */
        var sx = (0.5 + nx * f) * w, sy = (0.5 + ny * f) * h;
        /* distance, in device px, to the edge of the bent screen */
        var edge = Math.min(sx, w - sx, sy, h - sy);
        var a;
        if (edge <= 0) a = Math.min(1, 0.5 - edge);                 // outside the glass: black
        else {
          var line = sy % period;                                  // a scanline, bowed with the curve
          a = line < dpr ? 0.2 : 0;
          if (edge < rim) { var t = 1 - edge / rim; a = Math.max(a, 0.55 * t * t); } // shadow in the rim
          if (edge < 1) a = Math.max(a, 1 - edge);                 // antialias the edge
        }
        var i = (y * w + x) * 4;
        d[i] = 0; d[i + 1] = 0; d[i + 2] = 0; d[i + 3] = a * 255;
      }
    }
    c.putImageData(img, 0, 0);
  }

  function glass() {
    if (!tube) return;
    var on = root.dataset.crt === 'on' && root.dataset.theme !== 'paper';
    var cv = glassCanvas();
    if (!cv) return;
    if (!on) { cv.hidden = true; return; }
    cv.hidden = false;
    var key = tube.clientWidth + 'x' + tube.clientHeight + '@' + (window.devicePixelRatio || 1);
    if (key !== drawn) { drawGlass(cv, tube.clientWidth, tube.clientHeight); drawn = key; }
  }

  if (tube) {
    var rt = 0;
    addEventListener('resize', function () { clearTimeout(rt); rt = setTimeout(glass, 160); });
  }

  /* ----------------------------------------------------- spine drawer */

  function drawer(open) {
    root.classList.toggle('spine-open', open);
    document.querySelectorAll('[data-td-menu]').forEach(function (b) { b.setAttribute('aria-expanded', String(open)); });
  }
  document.addEventListener('click', function (e) {
    var menu = e.target.closest('[data-td-menu]');
    if (menu) { drawer(!root.classList.contains('spine-open')); return; }
    if (root.classList.contains('spine-open') && (e.target.closest('.td-spine a') || !e.target.closest('.td-spine'))) {
      drawer(false);
    }
  });

  /* --------------------------------------------- where-am-I on the spine
     The docs' rail lists pages, so the page being read opens in it: its own
     headings go under its name, those of the version on screen. The overview's
     and the Omarchy page's rails list their sections already. Either way the
     part you are reading is marked, and the rail stands where that mark shows. */

  var rail = document.querySelector('.td-spine'), spyOff = null;
  var scroller = tube || document.scrollingElement;
  function partsOfPage() {
    var here = rail && rail.querySelector('a[aria-current="page"]');
    if (!here) return;
    var old = rail.querySelector('.sub'); if (old) old.remove();
    var group = here.closest('.td-group'); if (group) group.classList.add('here');
    var panel = visiblePanel() || document.querySelector('.td-doc > .plain');
    if (!panel) return;
    var heads = panel.querySelectorAll('h2[id]'); if (heads.length < 2) heads = panel.querySelectorAll('h2[id], h3[id]');
    if (heads.length < 2) return;
    var ul = document.createElement('ul'); ul.className = 'sub'; ul.setAttribute('aria-label', 'On this page');
    heads.forEach(function (h) {
      var li = document.createElement('li'), a = document.createElement('a'), mark = h.querySelector('.hash');
      a.href = '#' + h.id; a.textContent = (mark ? h.textContent.replace(mark.textContent, '') : h.textContent).trim();
      li.appendChild(a); ul.appendChild(li);
    });
    here.parentNode.appendChild(ul);
  }
  function parts() {
    return !rail ? [] : Array.prototype.filter.call(rail.querySelectorAll('a[href^="#"]'), function (a) {
      return a.getAttribute('href').length > 1 && document.getElementById(a.getAttribute('href').slice(1));
    });
  }
  function spy() {
    if (spyOff) spyOff();
    var links = parts(); if (!links.length) return;
    var on = null, waiting = false, from = tube || window;
    function look() {
      waiting = false;
      var top = tube ? tube.getBoundingClientRect().top : 0, line = top + (innerHeight - top) * .34, now = links[0];
      links.forEach(function (a) { if (document.getElementById(a.getAttribute('href').slice(1)).getBoundingClientRect().top <= line) now = a; });
      if (scroller.scrollTop + scroller.clientHeight >= scroller.scrollHeight - 2 && scroller.scrollTop > 0) now = links[links.length - 1];
      /* a short part jumped to shares the top of the screen with the next one:
         the one asked for is the one you are at, while it is up there */
      var asked = links.filter(function (a) { return a.getAttribute('href') === location.hash; })[0];
      if (asked) { var at = document.getElementById(location.hash.slice(1)).getBoundingClientRect().top; if (at >= top - 4 && at <= line) now = asked; }
      if (now === on) return;
      if (on) { on.classList.remove('is-here'); on.removeAttribute('aria-current'); }
      on = now; on.classList.add('is-here'); on.setAttribute('aria-current', 'location'); keepInRail(on);
    }
    function soon() { if (!waiting) { waiting = true; requestAnimationFrame(look); } }
    from.addEventListener('scroll', soon, { passive: true }); addEventListener('resize', soon);
    spyOff = function () { from.removeEventListener('scroll', soon); removeEventListener('resize', soon); };
    look();
  }
  /* the rail scrolls on its own, so what it marks may be past its edge */
  function keepInRail(a) {
    if (!rail || rail.scrollHeight <= rail.clientHeight) return;
    var r = rail.getBoundingClientRect(), b = a.getBoundingClientRect();
    if (b.top < r.top + 8) rail.scrollTop += b.top - r.top - 60;
    else if (b.bottom > r.bottom - 8) rail.scrollTop += b.bottom - r.bottom + 60;
  }
  /* n and p: the next and the previous part of the page */
  var steppedAt = 0;
  function step(by) {
    var links = parts(); if (!links.length) return;
    /* pressed again before the page has got there, it counts from where it was going */
    var going = Date.now() - steppedAt < 900 ? location.hash : '';
    var at = links.findIndex(function (a) { return going ? a.getAttribute('href') === going : a.classList.contains('is-here'); });
    steppedAt = Date.now();
    var to = links[Math.min(links.length - 1, Math.max(0, at + by))];
    history.replaceState(null, '', to.getAttribute('href')); openFromHash();
  }

  /* -------------------------------------------------------- registers */

  /* A hash names a register (#technical), or anything inside one
     (#technical-keys): open the register that holds it, then go there. */
  var REGS = { brief: 'r-brief', story: 'r-story', technical: 'r-technical' };
  /* Whatever a jump lands on is lit for three seconds, then settles to a mark
     that stays until the next jump, by every route: a link, the rail, a key, a
     search hit, a page opened at a place. With words, the block that holds them
     is what is lit, and the words are lit inside it. */
  var lit = null, litTimer = 0;
  function land(el, words) {
    var target = el;
    if (words && words.length) {
      var has = function (n) { var t = n.textContent.toLowerCase(); return words.every(function (w) { return t.indexOf(w) >= 0; }); };
      var some = function (n) { return n.textContent.toLowerCase().indexOf(words[0]) >= 0; };
      var blocks = [], head = /^H[1-6]$/.test(el.tagName), root_ = head ? el.closest('.reg-panel, .plain, .td-doc') || document : el;
      root_.querySelectorAll('p, li, tr, pre, h2, h3, figcaption, dd').forEach(function (n) { blocks.push(n); });
      if (head) {
        var i = blocks.indexOf(el), j = i + 1;
        while (j < blocks.length && !/^H[23]$/.test(blocks[j].tagName)) j++;
        blocks = blocks.slice(Math.max(0, i), j);
      }
      target = blocks.find(has) || blocks.find(some) || el;
    }
    if (lit) lit.classList.remove('landed', 'settled');
    clearTimeout(litTimer);
    lit = target; lit.classList.remove('settled'); lit.classList.add('landed');
    litTimer = setTimeout(function () { if (lit) lit.classList.add('settled'); }, 3000);
    if (window.CSS && CSS.highlights) {
      CSS.highlights.delete('searched');
      if (words && words.length) {
        var ranges = [], walk = document.createTreeWalker(target, NodeFilter.SHOW_TEXT), node;
        while ((node = walk.nextNode())) words.forEach(function (w) {
          var t = node.nodeValue.toLowerCase(), at = -1;
          while ((at = t.indexOf(w, at + 1)) >= 0) { var r = new Range(); r.setStart(node, at); r.setEnd(node, at + w.length); ranges.push(r); }
        });
        if (ranges.length) CSS.highlights.set('searched', new (Function.prototype.bind.apply(Highlight, [null].concat(ranges)))());
      }
    }
    return target;
  }
  /* A page opened at a place is already there; only a jump within a page glides. */
  var arrived = false;
  function openFromHash() {
    var h = (location.hash || '').slice(1), words = null;
    try { h = decodeURIComponent(h); } catch (e) { /* a stray %: keep it as written */ }
    try { words = JSON.parse(sessionStorage.getItem('td-searched')); sessionStorage.removeItem('td-searched'); } catch (e) { /* no storage */ }
    if (!h) return;
    if (h === 'search') { history.replaceState(null, '', location.pathname); openPalette(); return; }
    var reg = REGS[h] && document.getElementById(REGS[h]), el = document.getElementById(h);
    if (reg) { reg.checked = true; if (scroller) scroller.scrollTop = 0; railParts(); if (!words || !el) return; }
    if (!el) return;
    var panel = el.closest('.reg-panel'), radio = panel && REGS[panel.id] && document.getElementById(REGS[panel.id]);
    if (radio && !radio.checked) { radio.checked = true; railParts(); }
    var target = land(el, words);
    requestAnimationFrame(function () { (target === el ? el : target).scrollIntoView({ block: target === el ? 'start' : 'center', behavior: arrived ? 'auto' : 'instant' }); arrived = true; });
  }
  function railParts() { partsOfPage(); spy(); }
  railParts();
  /* the same link pressed again changes no hash, so it is landed by hand */
  document.addEventListener('click', function (e) {
    var a = e.target.closest('a[href^="#"]');
    if (a && a.getAttribute('href') === location.hash && !e.ctrlKey && !e.metaKey && !e.shiftKey) { e.preventDefault(); openFromHash(); }
  });
  addEventListener('hashchange', openFromHash);
  document.querySelectorAll('.reg > input[name="register"]').forEach(function (r) {
    r.addEventListener('change', function () {
      var name = Object.keys(REGS).filter(function (k) { return REGS[k] === r.id; })[0];
      if (name) history.replaceState(null, '', '#' + name);
      railParts();
    });
  });

  /* Copy, scoped. The button is handed its own register panel and converts
     that alone; it never walks up to the article and back down, which is the
     defect that made a copy on the BFS articles return every register at
     once. */

  /* Puts text on the clipboard and says whether it got there: a browser may
     refuse (no permission, a page not served over https). */
  function copy(text, then) {
    window.__tdLastCopy = text;
    if (!navigator.clipboard || !navigator.clipboard.writeText) { then(false); return; }
    navigator.clipboard.writeText(text).then(function () { then(true); }, function () { then(false); });
  }
  /* Says it on the button for a moment. A second press while it is still said
     starts the moment again, and the button always goes back to its own words. */
  function sayOn(btn, words, ok, after) {
    if (btn.__tdWas === undefined) btn.__tdWas = btn.lastChild.nodeValue;
    clearTimeout(btn.__tdSaid);
    btn.classList.toggle('done', ok); btn.lastChild.nodeValue = words;
    btn.__tdSaid = setTimeout(function () {
      btn.classList.remove('done'); btn.lastChild.nodeValue = btn.__tdWas;
      if (after) after();
    }, 1400);
  }

  function toText(node) {
    var out = [];
    function walk(n) {
      if (n.nodeType === 3) { out.push(n.nodeValue.replace(/\s+/g, ' ')); return; }
      if (n.nodeType !== 1) return;
      if (n.matches('.reg-head, .td-copy, script, style, [aria-hidden="true"], svg')) return;
      var tag = n.tagName;
      if (/^H[1-6]$/.test(tag)) { out.push('\n\n' + n.textContent.trim() + '\n\n'); return; }
      if (tag === 'A') { out.push(n.textContent.trim() + ' (' + n.href + ')'); return; }
      if (tag === 'LI') { out.push('\n- '); n.childNodes.forEach(walk); return; }
      if (tag === 'TR') { out.push('\n' + Array.prototype.map.call(n.cells, function (c) { return c.textContent.trim(); }).join(' | ')); return; }
      if (tag === 'PRE') { var c = n.querySelector('code'); out.push('\n\n' + (c || n).textContent.replace(/\n$/, '') + '\n\n'); return; }
      if (tag === 'BR') { out.push('\n'); return; }
      var block = /^(P|DIV|SECTION|FIGURE|FIGCAPTION|UL|OL|TABLE|BLOCKQUOTE)$/.test(tag);
      if (block) out.push('\n\n');
      n.childNodes.forEach(walk);
      if (block) out.push('\n\n');
    }
    walk(node);
    return out.join('').replace(/[ \t]+\n/g, '\n').replace(/\n{3,}/g, '\n\n').trim();
  }

  function copyRegister(panel, btn) {
    var title = (document.querySelector('.td-doc h1') || {}).textContent || document.title;
    var label = panel.getAttribute('data-register') || '';
    var head = [
      title.trim(),
      'Source: Terminal Delight docs',
      'Register: ' + label,
      'Updated: ' + (document.querySelector('meta[name="td:updated"]') || {}).content,
      'Source URL: ' + location.href.split('#')[0] + '#' + panel.id,
      '', ''
    ].join('\n');
    var text = head + toText(panel);
    copy(text, function (ok) { if (btn) sayOn(btn, ok ? ' Copied' : ' Not copied', ok); });
  }

  /* A command block carries one copy button, which takes the commands and
     nothing else — no prompt, no comment header, no surrounding prose — as ONE
     line, the commands joined with && so a single paste runs them in order and
     stops at the first failure. Copying is said once, by the whole block
     throbbing, rather than by a second label beside the button. */
  document.querySelectorAll('pre.cmd').forEach(function (pre) {
    var b = document.createElement('button');
    b.className = 'td-copy'; b.type = 'button'; b.setAttribute('data-copy-code', '');
    b.setAttribute('aria-label', 'Copy these commands as one line');
    b.appendChild(document.createTextNode('⎘ copy'));
    pre.appendChild(b);
  });
  document.addEventListener('click', function (e) {
    var b = e.target.closest('[data-copy-code]');
    if (!b) return;
    var pre = b.closest('pre'), code = pre.querySelector('code');
    /* comment lines are dropped: joined into one line, a # would silence every command after it */
    var text = (code || pre).textContent.split('\n').map(function (l) { return l.trim(); })
      .filter(function (l) { return l && l.charAt(0) !== '#'; }).join(' && ');
    copy(text, function (ok) {
      pre.classList.remove('throb');
      if (ok) { void pre.offsetWidth; pre.classList.add('throb'); }
      sayOn(b, ok ? '✓ copied' : 'not copied', ok, function () { pre.classList.remove('throb'); });
    });
  });

  document.addEventListener('click', function (e) {
    var b = e.target.closest('[data-copy]');
    if (!b) return;
    var panel = b.dataset.copy === 'visible' ? visiblePanel() : b.closest('.reg-panel');
    if (panel) copyRegister(panel, b);
  });
  function visiblePanel() {
    var list = document.querySelectorAll('.reg-panel');
    for (var i = 0; i < list.length; i++) if (list[i].offsetParent !== null) return list[i];
    return null;
  }

  /* ---------------------------------------------------------- search
     Full text, from the search.json the docs build writes: one entry per
     heading of every register of every page. A query matches when every word
     in it appears in the entry's page title, heading or text; titles and
     headings count for more than body text. With the index missing (a page
     opened from disk, a failed fetch) the palette searches the spine's page
     titles instead, and says so. */

  var pal = null, index = null, indexState = '', renderPal = null;
  /* Asked for again each time the palette opens without it: a connection that
     was down a minute ago may be back. */
  function loadIndex(then) {
    if (index || indexState === 'loading') { then(); return; }
    indexState = 'loading';
    then();
    fetch('/search.json').then(function (r) { if (!r.ok) throw 0; return r.json(); })
      .then(function (d) { index = d; then(); }, function () { indexState = 'failed'; then(); });
  }
  function titlesOnly() {
    return Array.prototype.map.call(document.querySelectorAll('.td-spine a'), function (a) {
      var g = a.closest('.td-group');
      return { u: a.getAttribute('href'), t: a.textContent.trim(), g: g ? g.querySelector('h6').textContent : '', r: '', s: '', a: '', x: '' };
    });
  }
  function score(e, words, phrase) {
    var t = e.t.toLowerCase(), s = (e.s || '').toLowerCase(), x = (e.x || '').toLowerCase(), n = 0;
    for (var i = 0; i < words.length; i++) {
      var w = words[i], hit = false;
      if (t.indexOf(w) >= 0) { n += 10; hit = true; }
      if (s.indexOf(w) >= 0) { n += 6; hit = true; }
      if (x.indexOf(w) >= 0) { n += 1; hit = true; }
      if (!hit) return 0;
    }
    if (phrase && (t + ' ' + s + ' ' + x).indexOf(phrase) >= 0) n += 4;
    return n;
  }
  function find(all, words, phrase) {
    return all.map(function (e) { return { e: e, n: score(e, words, phrase) }; }).filter(function (h) { return h.n > 0; }).sort(function (a, b) { return b.n - a.n; });
  }
  /* All the words in one pass over the text itself: a pass per word would go on
     to find "mark" or "amp" in what the pass before had written. The longest
     first, so a word inside another does not cut it short. */
  function marked(text, words) {
    var safe = function (s) { return s.replace(/&/g, '&amp;').replace(/</g, '&lt;'); };
    var said = words.filter(function (w) { return w.length > 1; }).sort(function (a, b) { return b.length - a.length; })
      .map(function (w) { return w.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'); });
    if (!said.length) return safe(text);
    return text.split(new RegExp('(' + said.join('|') + ')', 'i')).map(function (s, i) { return i % 2 ? '<mark>' + safe(s) + '</mark>' : safe(s); }).join('');
  }
  /* The stretch of text holding the most of the words, cut at a space. */
  function snippet(x, words) {
    if (!x) return '';
    var lx = x.toLowerCase(), best = 0, most = -1;
    words.forEach(function (w) {
      for (var at = lx.indexOf(w), tries = 0; at >= 0 && tries < 12; at = lx.indexOf(w, at + 1), tries++) {
        var a = Math.max(0, at - 60), near = lx.slice(a, a + 220), n = words.filter(function (v) { return near.indexOf(v) >= 0; }).length;
        if (n > most) { most = n; best = a; }
      }
    });
    if (best) best = x.indexOf(' ', best) + 1;
    var end = best + 220 < x.length ? x.lastIndexOf(' ', best + 220) : x.length;
    return (best ? '…' : '') + marked(x.slice(best, end), words) + (end < x.length ? '…' : '');
  }
  var from = null, searchBox = document.querySelector('button.td-search');
  function openPalette() {
    if (!searchBox) return;
    from = document.activeElement;
    if (!pal) {
      pal = document.createElement('div');
      pal.className = 'td-pal';
      pal.innerHTML = '<div class="td-pal-box glass" role="dialog" aria-modal="true" aria-label="Search the docs">' +
        '<input type="search" role="combobox" aria-expanded="true" aria-controls="td-hits" autocomplete="off" spellcheck="false" placeholder="Search the docs" aria-label="Search the docs">' +
        '<p class="td-pal-foot"><span class="n" role="status"></span><span class="keys">↑ ↓ move · Enter open · Alt 1–9 jump · Esc close</span></p>' +
        '<ul id="td-hits" role="listbox" aria-label="Results"></ul></div>';
      document.body.appendChild(pal);
      var input = pal.querySelector('input'), list = pal.querySelector('ul'), said = pal.querySelector('.n');
      var cards = function () { return Array.prototype.slice.call(list.querySelectorAll('.hit')); };
      var choose = function (li, quiet) {
        var cur = list.querySelector('[aria-selected="true"]'); if (cur === li || !li) return;
        if (cur) cur.setAttribute('aria-selected', 'false');
        li.setAttribute('aria-selected', 'true'); input.setAttribute('aria-activedescendant', li.id);
        if (!quiet) li.scrollIntoView({ block: 'nearest' });
      };
      var render = renderPal = function () {
        var raw = input.value.trim().toLowerCase(), words = raw.split(/\s+/).filter(Boolean), all = index || titlesOnly(), most = false;
        var hits = !words.length ? all.filter(function (e) { return !e.s && (!e.r || e.r === 'Brief'); }).map(function (e) { return { e: e, n: 1 }; }) : find(all, words, raw);
        /* no place has every word: the places that have the most of them */
        for (var drop = 1; words.length > 1 && !hits.length && drop < words.length; drop++) {
          most = true;
          words.forEach(function (_, i) { hits = hits.concat(find(all, words.filter(function (w, j) { return j < i || j >= i + drop; }), '')); });
          hits = hits.filter(function (h, i) { return hits.findIndex(function (g) { return g.e === h.e; }) === i; }).sort(function (a, b) { return b.n - a.n; });
        }
        /* the pages in the order of their best hit, and each page's hits together */
        var pages = [], by = {};
        hits.forEach(function (h) { if (!by[h.e.u]) { by[h.e.u] = []; pages.push(h.e.u); } by[h.e.u].push(h); });
        said.textContent = !words.length ? (index ? pages.length + ' pages, full text' : indexState === 'failed' ? 'Page titles only: the search index did not load' : 'Page titles, until the search index has loaded')
          : !hits.length ? 'Nothing matches' + (index ? '' : ' in the page titles')
          : (most ? 'Nothing has every word. ' : '') + hits.length + (hits.length === 1 ? ' place on ' : ' places on ') + pages.length + (pages.length === 1 ? ' page' : ' pages');
        list.innerHTML = ''; var n = 0;
        pages.forEach(function (u) {
          if (n >= 40) return;
          if (words.length) { var g = document.createElement('li'); g.className = 'hg'; g.setAttribute('role', 'presentation'); g.textContent = by[u][0].e.t; list.appendChild(g); }
          by[u].slice(0, 4).forEach(function (h) {
            var e = h.e, li = document.createElement('li'), i = n++;
            li.className = 'hit'; li.id = 'td-hit-' + i; li.setAttribute('role', 'option'); li.setAttribute('aria-selected', String(i === 0));
            li.innerHTML = '<b></b><small></small>' + (words.length && e.x ? '<span class="snip"></span>' : '') + (i < 9 ? '<span class="hk">Alt ' + (i + 1) + '</span>' : '');
            li.firstChild.innerHTML = marked(e.s || e.t, words);
            li.children[1].textContent = [e.g, e.r].filter(Boolean).join(' · ');
            var sn = li.querySelector('.snip'); if (sn) sn.innerHTML = snippet(e.x, words);
            li.addEventListener('click', function () { go(e, words); });
            li.addEventListener('pointermove', function () { choose(li, true); });
            list.appendChild(li);
          });
        });
        if (words.length && !hits.length) list.innerHTML = '<li class="none" role="presentation">No page mentions that. Try one word, or the name on the button.</li>';
        list.scrollTop = 0; input.setAttribute('aria-activedescendant', n ? 'td-hit-0' : '');
      };
      var go = function (e, words) {
        closePalette(true);
        try { if (words.length) sessionStorage.setItem('td-searched', JSON.stringify(words)); } catch (x) { /* no storage: it lands on the heading */ }
        if (e.u === location.pathname && e.a) { history.replaceState(null, '', '#' + e.a); openFromHash(); }
        else location.href = e.u + (e.a ? '#' + e.a : '');
      };
      input.addEventListener('input', render);
      pal.addEventListener('keydown', function (e) {
        var c = cards(), at = c.findIndex(function (x) { return x.getAttribute('aria-selected') === 'true'; });
        if (e.key === 'ArrowDown' || e.key === 'ArrowUp') { e.preventDefault(); choose(c[Math.max(0, Math.min(c.length - 1, at + (e.key === 'ArrowDown' ? 1 : -1)))]); }
        else if (e.key === 'Enter' && c[at]) { e.preventDefault(); c[at].click(); }
        else if (e.altKey && /^[1-9]$/.test(e.key)) { e.preventDefault(); if (c[+e.key - 1]) c[+e.key - 1].click(); }
        else if (e.key === 'Tab') e.preventDefault();       // the box is the one thing here to type in
      });
      pal.addEventListener('click', function (e) { if (e.target === pal) closePalette(); });
    }
    pal.classList.add('open');
    loadIndex(renderPal);
    var box = pal.querySelector('input'); box.focus(); box.select();
  }
  function closePalette(gone) {
    if (!pal || !pal.classList.contains('open')) return;
    pal.classList.remove('open');
    if (!gone && from && from.focus) from.focus({ preventScroll: true });
  }
  document.addEventListener('click', function (e) { if (e.target.closest('button.td-search')) openPalette(); });
  document.addEventListener('keydown', function (e) {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') {
      var away = document.querySelector('a.td-search');
      if (searchBox || away) e.preventDefault();
      if (searchBox) openPalette(); else if (away) away.click();
    }
    else if (e.key === 'Escape') { closePalette(); drawer(false); }
  });

  syncControls();
  glass();
  openFromHash();
  /* A photograph opens whole, over the page, and Escape or a press puts it
     back. Without this script the link still opens the picture itself. */
  document.addEventListener('click', function (e) {
    var a = e.target.closest && e.target.closest('a[data-photo]');
    if (!a || e.ctrlKey || e.metaKey || e.shiftKey || !window.HTMLDialogElement) return;
    e.preventDefault();
    var d = document.createElement('dialog'), small = a.querySelector('img');
    d.className = 'td-photo';
    d.setAttribute('aria-label', 'Picture');
    d.innerHTML = '<img alt=""><button type="button" aria-label="Close the picture">Close</button>';
    d.firstChild.src = a.href; d.firstChild.alt = small ? small.alt : '';
    d.addEventListener('click', function () { d.close(); });
    d.addEventListener('keydown', function (k) { k.stopPropagation(); });
    d.addEventListener('close', function () { d.remove(); a.focus({ preventScroll: true }); });
    document.body.appendChild(d);
    d.showModal();
    d.lastChild.focus();
  });

  window.__tdShell = { step: step, land: land, glass: glass, copyRegister: copyRegister };
})();
