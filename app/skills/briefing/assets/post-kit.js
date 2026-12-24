// Posting kit: a brief that hands over a video to post carries the film, a drag of the real file, and the words
// to post, each copied in one click. brief.py inlines this file when the source has an element with data-post-kit.
// Markup and the drag helper's contract: reference/posting.md.
//
//   [data-post-drag="/abs/path.mp4"]   hand the real file to a native drag window at the pointer, through a local
//                                      helper named by window.POST_DRAG = {port, token}; with no helper, copy the path
//   [data-post-path="/abs/path.mp4"]   copy the path (then Ctrl+L in an upload dialog)
//   [data-post-copy]                   copy the text of the [data-post-text] inside the same [data-post-card]
//   [data-post-limit="280"]            on a card: count the text as X does (a link weighs 23) and flag it over the limit
(function () {
  'use strict';
  var style = document.createElement('style');
  style.textContent = [
    '.post-kit .post-card{margin:14px 0 0}',
    '.post-kit .post-text{white-space:pre-wrap;overflow-wrap:anywhere;font:500 15px/1.55 var(--sans,system-ui);',
    'color:var(--fgb,#eee);background:color-mix(in srgb,var(--bg,#000) 55%,transparent);border-radius:12px;padding:14px 16px;margin:8px 0}',
    '.post-kit .post-acts{display:flex;flex-wrap:wrap;gap:8px;align-items:center;margin-top:8px}',
    '.post-kit .post-count{font:600 12px/1 var(--mono,monospace);opacity:.75}',
    '.post-kit .post-count.over{color:var(--amb,#e0af68);opacity:1}',
    '.post-kit video{width:100%;display:block;border-radius:12px;background:#000}',
    '.post-toast{position:fixed;left:50%;bottom:28px;transform:translateX(-50%);z-index:9999;max-width:min(92vw,640px);',
    'padding:10px 16px;border-radius:12px;font:600 13px/1.4 var(--mono,monospace);color:#fff;',
    'background:rgba(20,20,28,.88);backdrop-filter:blur(8px);box-shadow:0 6px 24px #0008;pointer-events:none;opacity:0;transition:opacity .18s}',
    '.post-toast.on{opacity:1}'
  ].join('');
  document.head.appendChild(style);

  var toastEl, toastTimer;
  function toast(msg, ms) {
    if (!toastEl) { toastEl = document.createElement('div'); toastEl.className = 'post-toast'; toastEl.setAttribute('role', 'status'); document.body.appendChild(toastEl); }
    toastEl.textContent = msg; toastEl.classList.add('on');
    clearTimeout(toastTimer); toastTimer = setTimeout(function () { toastEl.classList.remove('on'); }, ms || 2600);
  }
  function copy(text) {
    if (navigator.clipboard && window.isSecureContext !== false) {
      return navigator.clipboard.writeText(text).catch(function () { return legacy(text); });
    }
    return legacy(text);
  }
  function legacy(text) {
    var t = document.createElement('textarea'); t.value = text; t.setAttribute('readonly', '');
    t.style.cssText = 'position:fixed;top:0;left:0;opacity:0'; document.body.appendChild(t); t.select();
    var ok = false; try { ok = document.execCommand('copy'); } catch (e) { ok = false; }
    t.remove(); return ok ? Promise.resolve() : Promise.reject(new Error('copy refused'));
  }
  // X weighs every link as 23 characters, whatever its length
  function xLength(text) { return text.replace(/https?:\/\/\S+/g, new Array(24).join('x')).length; }
  function cardText(card) { var t = card.querySelector('[data-post-text]'); return t ? t.textContent.replace(/^\n+|\s+$/g, '') : ''; }

  function count(card) {
    var out = card.querySelector('.post-count'); if (!out) return;
    var limit = parseInt(card.getAttribute('data-post-limit') || '0', 10), n = xLength(cardText(card));
    out.textContent = limit ? n + ' / ' + limit : n + ' characters';
    out.classList.toggle('over', !!limit && n > limit);
    if (limit && n > limit) out.title = 'over the limit for an X post without Premium';
  }
  document.querySelectorAll('[data-post-card]').forEach(count);

  function name(p) { return p.split('/').pop(); }
  function drag(p) {
    var D = window.POST_DRAG;
    if (!D || !D.port || !D.token) {
      return copy(p).then(function () { toast('No drag helper on this page: the path is copied. Press Ctrl+L in the upload dialog and paste.', 5200); },
                          function () { toast('No drag helper, and the browser refused the clipboard: ' + p, 7000); });
    }
    var q = new URLSearchParams({ t: D.token, p: p });
    fetch('http://127.0.0.1:' + D.port + '/drag?' + q, { mode: 'no-cors', cache: 'no-store' }).then(function () {
      toast('⇱ ' + name(p) + ' is waiting at your pointer: drag it into X', 3800);
    }, function () {
      copy(p).then(function () {}, function () {});
      toast('The drag helper is not answering' + (D.start ? ' (' + D.start + ')' : '') + '. The path is copied for Ctrl+L instead.', 7000);
    });
  }

  document.addEventListener('click', function (e) {
    var b = e.target.closest('[data-post-drag],[data-post-path],[data-post-copy]');
    if (!b || !b.closest('[data-post-kit]')) return;
    e.preventDefault();
    if (b.hasAttribute('data-post-drag')) return drag(b.getAttribute('data-post-drag'));
    if (b.hasAttribute('data-post-path')) {
      var p = b.getAttribute('data-post-path');
      return copy(p).then(function () { toast('Path copied: ' + name(p)); }, function () { toast('The browser refused the clipboard: ' + p, 7000); });
    }
    var card = b.closest('[data-post-card]'), text = card ? cardText(card) : '';
    if (!text) return toast('Nothing to copy here');
    copy(text).then(function () { toast('Copied: ' + (b.getAttribute('data-post-copy') || 'the text')); },
                    function () { toast('The browser refused the clipboard; select the text and copy it by hand', 6000); });
  });
})();
