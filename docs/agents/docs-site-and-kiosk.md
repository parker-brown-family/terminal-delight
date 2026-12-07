# The docs site, the kiosk and repository docs

Terminal Delight publishes two web surfaces built from this repository: the Omarchy
kiosk (`omarchy.html` and the root pages, served by GitHub Pages from `main`) and the
docs site (`docsite/`). Both bend their glass in a CRT post-pass, and both read some
of their content from the code. This page is what to know before changing either.

## Themes

- **A new kiosk palette needs a wallpaper and a filmed reel take.** `PALETTES` in
  `assets/kiosk-theme.js` is shared by the kiosk and the docs site, and `PALETTES[0]` is
  the default for both. `docsite/build.mjs` fails any palette without a wallpaper under
  `assets/omarchy/bg/` and a reel clip and poster under `assets/reel/`, so a new theme
  means filming a take with `~/Work/td-film-kit`, which is kept outside this repository
  on purpose. The docs site deploys with `docsite/deploy.sh`.
- **The tube snapshot sees stylesheets, not the glass.** `assets/td-glass.js` serialises `#tube`
  into an SVG foreignObject and bends it in WebGL, and three things the live page shows never
  reach it: inline style on `<html>` (paint palette roles into a `<style id="td-palette">`),
  `backdrop-filter` (turn it off inside the tube while CRT is on), and the wall behind the
  pane (hand it over as `window.TD_GLASS_WALL`; with none, the pane must be opaque). Any
  `filter` or `opacity` below 1 makes an element a backdrop root, so glass inside it stops
  blurring. Photograph a new tubed surface with CRT on; headless starts in the paper theme,
  where the tube is off, so switch to glass first.
- **On a web page, warp the glass, never the text.** An SVG `feDisplacementMap` over live text
  is evaluated nearest-pixel, so glyphs and 1px rules break wherever the displacement crosses
  a pixel (laying out at 2x does not help). Keep page text flat and draw the curve on an
  overlay (bowed scanlines, a cushion edge, a rim shadow: `glass()` in `assets/td-shell.js`).
  A real warp is only for content drawn into a canvas yourself. The prior research is
  `~/BROWN-FAMILY-SPORTS/Software/curved-glass-web/docs/LESSONS.md`.

## Pages stamped with a commit

- **Re-trace a stamped page before pointing a new reader at it.** Pages such as
  `docsite/pages/keys.html` say which commit they are true of (`trueOf`). Before a new
  consumer reads one (the Omarchy key sheet, `scripts/td-keybindings`, reads that page),
  run `git log <trueOf>..HEAD` over the files the page cites and fix the page first; the
  Keys page was five keys behind after eighteen days. The docs build checks only the
  F1 sheet against `app/src/main.rs`, not the Keys page against `app/src/keylayer.rs`.

## The docs site

- **`docs/features/` is a map, not a source.** Those pages point at the docs site; the site
  is the one traced copy, because a second copy drifts with nothing tying it to the change
  that alters the code. Read the code, or a site page after checking its `trueOf`. Trust
  `git branch -r --contains <sha>` over which CHANGELOG section a change sits in.
