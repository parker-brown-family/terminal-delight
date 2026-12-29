/* Terminal Delight's page probe: run inside the brief, after it has loaded, by
 * the snapshot engine (docview/snapshot.rs). It never changes the page's
 * layout and never touches the file; it reports where things are.
 *
 * Everything here reads the page the brief's OWN notes.js produced. The
 * corpus carries ten different copies of notes.js (three releases, seven
 * hand-edited forks), so TD never re-implements the tagging: it asks the page
 * which elements were tagged, and with what ids.
 *
 * Rects are CSS px in page coordinates (scroll added back), except inside a
 * dialog render, where they are relative to the dialog's own box. A 0 x 0
 * rect is reported as it is and read on the Rust side as "not laid out"
 * (inside a closed dialog, or display: none), never as a place.
 *
 * Installed once per page; calling it again is harmless. Evaluated with
 * returnByValue, so every answer is plain JSON.
 */
(function () {
  'use strict';
  if (window.__terminalDelight) return;

  /* The page's own notes chrome is drawn into the picture otherwise: the fixed
     notebar lands over body text in the first viewport, and the note-count
     badges go stale the moment TD adds a note. Hidden with visibility, which
     keeps every box where it was: the spike measured that this moved no anchor
     in any of 119 files.
     The rule notes.css draws down the left edge of an anchor with notes goes
     too. A box-shadow takes no space, so nothing moves; and a picture that
     carried it would be a picture of the notes as they were when it was taken,
     wrong the moment a note is added or deleted, while TD draws its own rule
     from the file (docview/notes_ui.rs). The picture shows the page; the notes
     are drawn over it. */
  var HIDE = '.notebar, .note-btn, .concur-zone, nav.sections[data-reader-ui] { visibility: hidden !important; }\n' +
    '.notable.has-note, tr.notable.has-note > td:first-child { box-shadow: none !important; }';

  function hideNotesUi() {
    if (document.getElementById('td-hide-notes-ui')) return;
    var s = document.createElement('style');
    s.id = 'td-hide-notes-ui';
    s.textContent = HIDE;
    (document.head || document.documentElement).appendChild(s);
  }

  /* Inside a closed <details>, apart from its own <summary>, nothing is drawn,
     but Chromium still lays it out (the drawer is content-visibility: hidden),
     so getBoundingClientRect answers with a real box over whatever IS drawn
     there. A storyboard with 427 of its 594 anchors in closed drawers had two
     and three note buttons stacked on every visible element, and a note left
     "on a heading" landed on a hidden row. Reported 0 x 0, which the Rust side
     already reads as not laid out. */
  function drawerHides(el) {
    /* Every closed drawer around it, not the nearest alone: the summary of a
       closed drawer is drawn, unless that drawer is itself inside a closed one. */
    for (var d = el.closest('details:not([open])'); d; d = d.parentElement && d.parentElement.closest('details:not([open])')) {
      var s = d.querySelector(':scope > summary');
      if (!s || !s.contains(el)) return true;
    }
    return false;
  }

  function box(el, dx, dy) {
    if (!el) return null;
    var r = el.getBoundingClientRect();
    if (drawerHides(el)) return { x: r.x + dx, y: r.y + dy, w: 0, h: 0 };
    return { x: r.x + dx, y: r.y + dy, w: r.width, h: r.height };
  }

  function dialogOf(el) {
    var d = el.closest('dialog');
    return d ? (d.id || null) : null;
  }

  /* HOOK for the notes layer: every element the brief's notes.js tagged, in
     document order, with the page's own (hidden) note button and concur zone,
     so TD can draw its buttons exactly where a browser draws them. */
  function anchorsIn(root, dx, dy) {
    return Array.prototype.map.call(root.querySelectorAll('.notable'), function (el) {
      return {
        nid: el.dataset.nid || '',
        title: el.dataset.ntitle || '',
        tag: el.tagName.toLowerCase(),
        dialog: dialogOf(el),
        rect: box(el, dx, dy),
        button: box(el.querySelector(':scope > .note-btn'), dx, dy),
        concur_zone: box(el.querySelector(':scope > .concur-zone'), dx, dy),
        choices: choiceOptions(el, dx, dy),
        /* What the page's own notes.js shows on it: a save reads the written
           file back and checks these against what it wrote. */
        has_note: el.classList.contains('has-note'),
        has_concur: el.classList.contains('has-concur')
      };
    });
  }

  // Keep cards grouped under the same decision nid that notes.js uses.
  function choiceOptions(el, dx, dy) {
    var selector = window.CHOICE_TARGETS || '.choice';
    if (!el.matches(selector)) return [];
    var group = el.querySelector('.options');
    if (!group || group.closest(selector) !== el) return [];
    return Array.from(group.querySelectorAll('.option')).filter(function (card) {
      return card.closest(selector) === el;
    }).map(function (card) {
      var h = card.querySelector('h4');
      return {
        rect: box(card, dx, dy),
        name: card.dataset.option || (h ? h.textContent : '').replace(/\s+/g, ' ').trim(),
        recommended: card.hasAttribute('data-rec'),
        // notes.js leaves presses on a card's controls to those controls.
        controls: Array.from(card.querySelectorAll('a, button, summary, input, textarea, [data-dlg]'),
          function (control) { return box(control, dx, dy); }).filter(function (r) { return r.w > 0 && r.h > 0; })
      };
    });
  }

  function here() {
    return location.href.split('#')[0];
  }

  /* The element a fragment names, found the way a browser finds it: the
     first element with that id, else the first <a> with that name. */
  function named(id) {
    var t = document.getElementById(id);
    if (t) return t;
    var byName = document.getElementsByName(id);
    for (var i = 0; i < byName.length; i++) {
      if (byName[i].tagName === 'A') return byName[i];
    }
    return null;
  }

  /* Where the element a fragment names starts, or null when it names
     nothing that is laid out. A fragment of "top" naming nothing is the top
     of the page, as it is in a browser. */
  function topOf(id, dy) {
    var t = named(id);
    if (!t) return id.toLowerCase() === 'top' ? 0 : null;
    var r = t.getBoundingClientRect();
    if (!r.width && !r.height) return null;
    return r.y + dy;
  }

  /* HTML href is a string; SVG href is an SVGAnimatedString. Let an HTML
     anchor resolve SVG's current value against this document's base, including
     the browser's raw-string fallback for malformed URLs. */
  function resolvedHref(a) {
    if (typeof a.href === 'string') return a.href;
    var resolver = document.createElement('a');
    resolver.href = a.href && typeof a.href.animVal === 'string'
      ? a.href.animVal : a.getAttribute('href');
    return resolver.href;
  }

  /* Where a same-page fragment's target starts, or null when it names nothing. */
  function fragmentTop(url, dy) {
    var hash = url.indexOf('#');
    if (hash < 0 || url.slice(0, hash) !== here()) return null;
    var id = url.slice(hash + 1);
    try { id = decodeURIComponent(id); } catch (e) { /* keep it as written */ }
    if (!id) return 0;
    return topOf(id, dy);
  }

  /* Every name a fragment arriving from another document can use, each id
     and each <a name>, once, with where the element it picks starts: the
     same lookup a link on the page itself gets. */
  function targetsIn(dy) {
    var seen = Object.create(null);
    var out = [];
    Array.prototype.forEach.call(document.querySelectorAll('[id], a[name]'), function (el) {
      [el.id, el.tagName === 'A' ? el.getAttribute('name') : ''].forEach(function (id) {
        if (!id || seen[id]) return;
        seen[id] = true;
        out.push({ id: id, top: topOf(id, dy) });
      });
    });
    return out;
  }

  function linksIn(root, dx, dy) {
    return Array.prototype.map.call(root.querySelectorAll('a[href]'), function (a) {
      var resolved = resolvedHref(a);
      return {
        href: a.getAttribute('href'),
        resolved: resolved,
        rect: box(a, dx, dy),
        dialog: dialogOf(a),
        fragment_top_css: fragmentTop(resolved, window.scrollY)
      };
    });
  }

  /* HOOK for clips: every <video> and <audio> outside a dialog, in document
     order, with its box and the file it plays, and whether it is a sound.
     The picture TD shows is a photograph, so the player in it cannot play; a
     press on its box opens the file as a clip over the page instead. The
     file is the source the browser chose, else the first <source>, else the
     src attribute, each as the browser resolved it. A film or a sound the
     page carries inside itself is a data: address, reported whole for TD to
     keep as a file. One fed by a script (a blob, a stream) names no file:
     null. */
  function videosIn(root, dx, dy) {
    var out = [];
    Array.prototype.forEach.call(root.querySelectorAll('video, audio'), function (v) {
      if (v.closest('dialog')) return;
      var src = v.currentSrc || '';
      if (!src) {
        var first = v.querySelector('source[src]');
        if (first) src = first.src;
        else if (v.getAttribute('src')) src = v.src;
      }
      if (/^(blob|mediastream):/i.test(src)) src = '';
      out.push({
        src: src || null,
        rect: box(v, dx, dy),
        sound: v.tagName === 'AUDIO'
      });
    });
    return out;
  }

  function openersIn(root, dx, dy) {
    return Array.prototype.map.call(root.querySelectorAll('[data-dlg]'), function (b) {
      return { dialog: b.dataset.dlg, rect: box(b, dx, dy), inside: dialogOf(b) };
    });
  }

  /* What a press on the page does something to that TD does not answer
     itself, for TD to hand the press through to (docs/plans/html-press-through).
     Links, dialog buttons and choice cards are TD's own and left out, as is
     anything inside a dialog (TD draws dialogs from a render of their own) and
     the page's notes chrome. Outermost only: a press anywhere inside a control
     is a press on it. A hover-card mark is a hover, never a control. */
  var PRESS = 'button, summary, label, select, textarea, input:not([type=hidden]), [onclick], ' +
    '[role=button], [role=tab], [role=switch], [role=checkbox], [role=radio], [role=menuitem], ' +
    '[tabindex]:not([tabindex="-1"])';
  var HOVER = '[data-tip], [data-tip-ref]';

  function inside(el, marked) {
    for (var a = el.parentElement; a; a = a.parentElement) if (marked.has(a)) return true;
    return false;
  }

  function placed(el, dx, dy) {
    var b = box(el, dx, dy);
    return b && b.w > 0 && b.h > 0 ? b : null;
  }

  function controlsIn(dx, dy) {
    var out = [], marked = new Set();
    var all = document.body ? document.body.querySelectorAll('*') : [];
    for (var i = 0; i < all.length && out.length < 4000; i++) {
      var e = all[i];
      if (ours(e) || e.closest('a[href], [data-dlg], .choice, dialog') || e.matches(HOVER)) continue;
      if (!e.matches(PRESS) && getComputedStyle(e).cursor !== 'pointer') continue;
      if (inside(e, marked)) continue;
      marked.add(e);
      var b = placed(e, dx, dy);
      if (b) out.push(b);
    }
    return out;
  }

  function hoversIn(dx, dy) {
    var out = [];
    Array.prototype.forEach.call(document.querySelectorAll(HOVER), function (e) {
      if (out.length >= 4000 || ours(e) || e.closest('dialog')) return;
      var b = placed(e, dx, dy);
      if (b) out.push(b);
    });
    return out;
  }

  function contentDialogs() {
    return Array.prototype.filter.call(document.querySelectorAll('dialog'), function (d) {
      return d.id !== 'd-note' && d.id !== 'd-export';
    });
  }

  /* Whether the brief's own notes.js takes concurs: only a script that makes
     concur zones says so. A .concur-zone in the markup does not — one
     brief in the archive, a sticker study from before the concur release,
     draws its own, and its notes.js never reads a concurs island, so a
     stamp written there would never show (the read-back after a save found
     it). */
  function concurSupport(tagged) {
    var scripts = document.querySelectorAll('script:not([src])');
    for (var i = 0; i < scripts.length; i++) {
      if (scripts[i].textContent.indexOf('function concurZones') >= 0) return 'Supported';
    }
    return tagged ? 'NotSupported' : 'Unknown';
  }

  /* How far the most-overflowing scroller inside a dialog would scroll. */
  function overflow(d) {
    var need = 0;
    [d].concat(Array.prototype.slice.call(d.querySelectorAll('*'))).forEach(function (el) {
      var o = getComputedStyle(el).overflowY;
      if (o === 'visible') return;
      var extra = el.scrollHeight - el.clientHeight;
      if (extra > 1 && extra > need) need = extra;
    });
    return need;
  }

  window.__terminalDelight = {
    extract: function () {
      hideNotesUi();
      window.scrollTo({ top: 0, behavior: 'instant' });
      var dx = window.scrollX, dy = window.scrollY;
      var tagged = document.querySelectorAll('.notable').length;
      var diagnostics = (window.__tdErrors || []).map(function (m) { return 'page error: ' + m; });
      var dialogs = [];
      contentDialogs().forEach(function (d) {
        if (d.id) dialogs.push(d.id);
        else diagnostics.push('a dialog without an id cannot be opened');
      });
      var openers = openersIn(document, dx, dy);
      openers.forEach(function (o) {
        if (!document.getElementById(o.dialog)) diagnostics.push('opener for a missing dialog: ' + o.dialog);
      });
      var file = null;
      if (tagged) file = window.NOTES_FILE || (location.pathname.split('/').pop() || 'decision-brief.html');
      return {
        height_css: Math.max(document.documentElement.scrollHeight, document.body ? document.body.scrollHeight : 0),
        notes_file: file,
        reading_layout: (function () {
          if (!window.BriefReading || !window.BriefReading.describe) return null;
          try { var m = JSON.parse(document.getElementById('brief-meta').textContent);
            return { document: m.id, revision: m.revision, targets: window.BriefReading.describe() };
          } catch (e) { return null; }
        })(),
        capability: {
          notes_islands: document.querySelectorAll('[id="report-notes"]').length,
          concurs_island: !!document.getElementById('report-concurs'),
          tagged: tagged,
          concur: concurSupport(tagged)
        },
        anchors: anchorsIn(document, dx, dy),
        links: linksIn(document, dx, dy).filter(function (l) { return !l.dialog; }),
        targets: targetsIn(dy),
        openers: openers.filter(function (o) { return !o.inside; }),
        dialogs: dialogs,
        diagnostics: diagnostics,
        videos: videosIn(document, dx, dy),
        controls: controlsIn(dx, dy),
        hovers: hoversIn(dx, dy)
      };
    },

    /* Open a dialog by id, the way its button would, and say how far its
       body would still scroll at this viewport. */
    dialogOpen: function (id) {
      hideNotesUi();
      window.scrollTo(0, 0);
      var d = document.getElementById(id);
      if (!d || d.tagName !== 'DIALOG') return { ok: false, overflow: 0 };
      if (!d.open) {
        try { d.showModal(); } catch (e) { return { ok: false, overflow: 0, error: String(e) }; }
      }
      return { ok: d.open, overflow: overflow(d) };
    },

    /* The open dialog's box, in viewport coordinates (the page is at the
       top), and everything inside it relative to that box. */
    dialogMeasure: function (id) {
      var d = document.getElementById(id);
      if (!d || !d.open) return null;
      var r = d.getBoundingClientRect();
      var dx = -r.x, dy = -r.y;
      return {
        rect: { x: r.x, y: r.y, w: r.width, h: r.height },
        overflow: overflow(d),
        anchors: anchorsIn(d, dx, dy),
        links: linksIn(d, dx, dy),
        openers: openersIn(d, dx, dy),
        closers: Array.prototype.map.call(d.querySelectorAll('[data-close]'), function (b) {
          return box(b, dx, dy);
        })
      };
    },

    dialogClose: function (id) {
      var d = document.getElementById(id);
      if (d && d.open) d.close();
      return true;
    },

    /* A press or a hover TD hands through to the page
       (docs/plans/html-press-through). arm() runs before the input event,
       settle() after it. Between them the page's own script answers the event
       as it would in a browser; TD only watches what changed. */
    arm: function (docY) {
      /* A new window has no pane to land in. (alert, confirm and prompt are
         answered by the DevTools client for every page: docview/cdp.rs.) A
         link is TD's to follow and never reaches here. */
      window.open = function () { return null; };
      /* The viewport is one screen; a point below it is brought into it. */
      var top = window.scrollY, vh = window.innerHeight;
      /* Instantly: briefs ask for smooth scrolling, and a smooth scroll is still
         at the top when the event lands. */
      if (docY < top + 8 || docY > top + vh - 8) window.scrollTo({ top: Math.max(0, docY - vh / 2), behavior: 'instant' });
      changed = [];
      if (!watcher) {
        watcher = new MutationObserver(function (list) {
          list.forEach(function (m) {
            if (m.type === 'childList') {
              Array.prototype.forEach.call(m.addedNodes, function (n) { changed.push(n.nodeType === 1 ? n : n.parentElement); });
              if (m.removedNodes.length) changed.push(m.target);
            } else {
              changed.push(m.type === 'characterData' ? m.target.parentElement : m.target);
            }
            quietSince = performance.now();
          });
        });
        watcher.observe(document.documentElement, { subtree: true, childList: true, attributes: true, characterData: true });
        /* A script that takes the page to another file fires this as the
           navigation begins, before the new document replaces this one. */
        window.addEventListener('beforeunload', function () { leaving = true; });
        /* Ticking a box or a radio changes a property, not the markup, so the
           watcher above never sees it: the page's own change and input
           events say it instead. A radio unticks its neighbours too. */
        function felt(e) {
          var t = e.target;
          if (!t || t.nodeType !== 1) return;
          changed.push(t.closest('label') || t);
          if (t.type === 'radio' && t.name) {
            Array.prototype.forEach.call(document.getElementsByName(t.name), function (r) { changed.push(r.closest('label') || r); });
          }
          quietSince = performance.now();
        }
        document.addEventListener('change', felt, true);
        document.addEventListener('input', felt, true);
        /* A select list opens a popup of the browser's own, outside the page,
           which no photograph of the page holds. It is opened inside the page
           instead, as a list, and closes once an option is pressed. */
        document.addEventListener('mousedown', function (e) {
          var s = e.target && e.target.closest ? e.target.closest('select') : null;
          if (unfolded && unfolded !== s) fold(unfolded);
          if (s && !s.multiple && !(s.size > 1) && !s.disabled) {
            e.preventDefault();
            unfolded = s;
            justUnfolded = true;
            s.setAttribute('data-td-size', s.getAttribute('size') || '');
            s.size = Math.min(Math.max(s.options.length, 2), 10);
            changed.push(s);
            quietSince = performance.now();
          }
        }, true);
        document.addEventListener('click', function (e) {
          if (justUnfolded) { justUnfolded = false; return; }
          if (unfolded && unfolded.contains(e.target)) fold(unfolded);
        }, true);
        document.addEventListener('change', function (e) { if (e.target === unfolded) fold(unfolded); }, true);
      }
      quietSince = performance.now();
      /* A scroll's event fires a frame later, and a page may close what the
         pointer opens on scroll (the hover card does): the event goes in
         only once the scroll has been told. */
      if (window.scrollY === top) return window.scrollY;
      return new Promise(function (done) {
        requestAnimationFrame(function () { requestAnimationFrame(function () { done(window.scrollY); }); });
      });
    },

    /* Resolves once the page has been quiet for `quiet` ms, and no sooner than
       `least` ms (a hover card opens after a rest of its own), nor later than
       `most`. Answers whether anything changed, and the area it changed, in
       page coordinates: what the mutations touched and what the pointer is
       over, so a hover card and a :hover style are both inside it. */
    settle: function (least, quiet, most) {
      var start = performance.now();
      return new Promise(function (done) {
        function check() {
          var now = performance.now();
          if (now - start < most && (now - start < least || now - quietSince < quiet)) {
            requestAnimationFrame(check);
            return;
          }
          requestAnimationFrame(function () { done(measureChange()); });
        }
        requestAnimationFrame(check);
      });
    },

    /* A choice card picked in the reader, drawn as the brief's notes script
       draws a pick: the card named takes .picked and the decision .has-pick
       (decision-brief/assets/notes.js, showPicks). `name` null takes the pick
       away. Answers the pick it replaced and the area to photograph, in page
       coordinates, wide enough for the pill above a card and its glow. */
    showPick: function (nid, name) {
      var el = null;
      Array.prototype.forEach.call(document.querySelectorAll('[data-nid]'), function (e) {
        if (!el && e.getAttribute('data-nid') === nid && e.querySelector('.option')) el = e;
      });
      if (!el) return null;
      function optionName(o) {
        var h = o.querySelector('h4');
        return o.getAttribute('data-option') || (h ? h.textContent : '').replace(/\s+/g, ' ').trim();
      }
      var opts = el.querySelectorAll('.option'), was = null, lit = false;
      Array.prototype.forEach.call(opts, function (o) { if (o.classList.contains('picked')) was = optionName(o); });
      Array.prototype.forEach.call(opts, function (o) {
        var on = name !== null && optionName(o) === name;
        o.classList.toggle('picked', on);
        o.setAttribute('aria-checked', on ? 'true' : 'false');
        lit = lit || on;
      });
      el.classList.toggle('has-pick', lit);
      var box = (el.querySelector('.options') || el).getBoundingClientRect(), pad = 28;
      var x = Math.max(0, box.left + window.scrollX - pad), y = Math.max(0, box.top + window.scrollY - pad);
      var w = Math.min(document.documentElement.scrollWidth - x, box.width + 2 * pad);
      return { was: was, area: { x: x, y: y, w: w, h: box.height + 2 * pad } };
    },

    /* Back to the page as it is photographed: at the top. */
    rest: function () {
      /* A focus ring, or a hover card opened on focus, is not the page as
         it rests. */
      var f = document.activeElement;
      if (f && f !== document.body && f.blur) f.blur();
      window.scrollTo({ top: 0, behavior: 'instant' });
      changed = [];
      return true;
    }
  };

  var watcher = null, changed = [], quietSince = 0, leaving = false;
  var unfolded = null, justUnfolded = false;

  /* A select list opened in the page goes back to how it was. */
  function fold(s) {
    var was = s.getAttribute('data-td-size');
    if (was) s.setAttribute('size', was); else s.removeAttribute('size');
    s.removeAttribute('data-td-size');
    if (unfolded === s) unfolded = null;
    changed.push(s);
    quietSince = performance.now();
  }

  function ours(el) {
    return !el || el === document.documentElement || el === document.body || el.id === 'td-hide-notes-ui' ||
      !!(el.closest && el.closest('.notebar, .note-btn, .concur-zone, nav.sections[data-reader-ui], #brief-name-cards'));
  }

  function measureChange() {
    var sx = window.scrollX, sy = window.scrollY, vw = window.innerWidth;
    var x0 = Infinity, y0 = Infinity, x1 = -Infinity, y1 = -Infinity, n = 0;
    function take(el) {
      if (!el || !el.getBoundingClientRect || ours(el)) return;
      var r = el.getBoundingClientRect();
      if (!r.width || !r.height) return;
      x0 = Math.min(x0, r.left + sx); y0 = Math.min(y0, r.top + sy);
      x1 = Math.max(x1, r.right + sx); y1 = Math.max(y1, r.bottom + sy);
      n++;
    }
    var real = changed.filter(function (el) { return !ours(el); });
    real.forEach(take);
    var hovered = document.querySelectorAll(':hover');
    var deepest = hovered.length ? hovered[hovered.length - 1] : null;
    take(deepest);
    var area = n ? {
      x: Math.max(0, Math.floor(x0) - 4), y: Math.max(0, Math.floor(y0) - 4),
      w: Math.min(vw, Math.ceil(x1) + 4) - Math.max(0, Math.floor(x0) - 4),
      h: Math.ceil(y1) + 4 - Math.max(0, Math.floor(y0) - 4)
    } : null;
    return {
      left: leaving,
      mutated: real.length > 0,
      area: area,
      height: Math.ceil(document.documentElement.scrollHeight),
      scroll_y: sy
    };
  }

  /* The page as it will be photographed, from the moment the probe is in:
     the snapshot engine starts the first screenshot while extract() is still
     reading, so nothing extract() does may change a pixel after this. */
  hideNotesUi();
  window.scrollTo(0, 0);
})();
