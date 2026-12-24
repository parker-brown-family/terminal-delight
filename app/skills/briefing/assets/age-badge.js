// The tab badge: the brief's two-letter project symbol over its age, on a colour that reddens with age.
// Ten steps, Parker's (2026-11-30): under 10 min, 10 and 30 min, 1, 2, 4 and 8 h, then 1, 3 and 7 days.
// Past a day the label keeps counting (2d, 5d, 2w) while the colour changes only at 1, 3 and 7 days.
// Age counts from the build (brief-meta built_at), never from the file's date: a reading session
// rewrites the file. No build time draws a grey "?" rather than a guessed age; no project draws "?". The symbol is capital then lowercase, like an element: HALO is Ha, terminal delight is Td.
(function () {
  var STEPS = [[0, 'now'], [10, '10m'], [30, '30m'], [60, '1h'], [120, '2h'], [240, '4h'], [480, '8h'], [1440, null], [4320, null], [10080, null]];
  var FILL = ['#efe6cf', '#f3dca0', '#f5cd72', '#f2b450', '#ec9a3c', '#e47c32', '#d85f2c', '#c84428', '#b02c24', '#8f1d1d'];
  var INK = '#2b1a0e', PALE = '#fff6ec', UNKNOWN = '#8d8d8d';

  function step(minutes) { var i = 0; for (var k = 0; k < STEPS.length; k++) { if (minutes >= STEPS[k][0]) i = k; } return i; }
  function label(minutes) {
    var i = step(minutes); if (STEPS[i][1]) return STEPS[i][1];
    var days = Math.floor(minutes / 1440); if (days < 7) return days + 'd';
    var weeks = Math.floor(days / 7); return weeks < 10 ? weeks + 'w' : 'old';
  }
  function escape(s) { return String(s).replace(/[&<>"]/g, function (c) { return { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]; }); }
  // Periodic-table layout (Parker, 2026-11-30): a two-letter symbol on top, the age below, both as big as 32 units allow.
  function svg(symbol, minutes) {
    var known = typeof minutes === 'number' && isFinite(minutes);
    var m = known ? Math.max(0, minutes) : 0, i = step(m);
    var fill = known ? FILL[i] : UNKNOWN, ink = known && i >= 6 ? PALE : INK, text = known ? label(m) : '?';
    return '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">' +
      '<rect x="0.6" y="0.6" width="30.8" height="30.8" rx="4.5" fill="' + fill + '" stroke="' + INK + '" stroke-width="1.2"/>' +
      '<text x="16" y="15.5" text-anchor="middle" font-family="DejaVu Sans,Arial,sans-serif" font-weight="800" font-size="16" letter-spacing="-0.6" fill="' + ink + '">' + escape(symbol) + '</text>' +
      '<text x="16" y="29.6" text-anchor="middle" font-family="DejaVu Sans Condensed,DejaVu Sans,Arial,sans-serif" font-weight="800" font-size="' + (text.length > 2 ? 11.5 : 14) + '" letter-spacing="-0.4" fill="' + ink + '">' + text + '</text></svg>';
  }

  var meta = {};
  try { var node = document.getElementById('brief-meta'); if (node) meta = JSON.parse(node.textContent) || {}; } catch (e) { meta = {}; }
  var built = meta.built_at ? Date.parse(meta.built_at) : NaN;
  var project = meta.project && meta.project.name ? meta.project : null;
  var symbol = project && (project.symbol || project.letter) ? (project.symbol || project.letter) : '?';
  var baseTitle = document.title;

  function minutesOld() { return isFinite(built) ? (Date.now() - built) / 60000 : null; }
  function paint() {
    var link = document.querySelector('link[rel="icon"][data-brief-age]');
    if (!link) { link = document.createElement('link'); link.rel = 'icon'; link.setAttribute('data-brief-age', ''); document.head.appendChild(link); }
    link.type = 'image/svg+xml';
    link.href = 'data:image/svg+xml,' + encodeURIComponent(svg(symbol, minutesOld()));
  }
  // The date rides at the end of the hover title, so a crowded tab strip still shows the title's first words.
  if (isFinite(built)) {
    var when = new Date(built).toLocaleString(undefined, { day: 'numeric', month: 'short', year: 'numeric', hour: '2-digit', minute: '2-digit' });
    document.title = baseTitle + ' · ' + when;  // the symbol is the badge's; the project's name is never shown
  }
  paint();
  setInterval(paint, 60000);
  document.addEventListener('visibilitychange', paint);
  window.addEventListener('focus', paint);
  window.BRIEF_AGE_BADGE = { svg: svg, label: label, step: step };
})();
