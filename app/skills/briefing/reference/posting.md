# Posting a Video

A brief that hands over a finished video to post is a **posting brief**. Its job is to get the post out in one sitting: drag the film into X, then paste the post and the follow-up. Parker, 2026-11-28: the brief for posting video content *"should follow our cinema delight click to drag format, and have 2 copy elements a) the post itself - short quippy summary (reads like an actual X post) … b) follow up post: all the relevant links + terms of the art if applicable + maybe a bit more of an explanation"*.

## What it holds, in order

1. **The film**, playable in the page, with **⇱ drag** (the real file at the pointer, to drop into X's upload box) and **⧉ path** (the path, for Ctrl+L in an upload dialog).
2. **a) The post.** It reads like a person's post, not a press line: one short line per story, a quip, a doubt, a shrug, a question. A take may be wry; a fact in it is still one the film says. No hashtags, no emoji. It carries a counter that weighs links as X does and flags anything over 280.
3. **b) The follow-up**, posted as a reply under it: every story with a sentence saying what it is and its primary link, then **Terms of the Art** if the film used any (each term with the page that defines it), then where the full sources live. This is where the explanation and the links go, so the post can stay short.

Each copy card shows the whole text it copies, so the reader edits by eye before pasting. Put this section first: it is the action the page exists for. What was picked, what it beat and the review notes follow it.

The words are drafted for the reader to rewrite. Keep what they actually posted beside the draft (for the AI News, `posted.json`), and read those pairs before drafting the next one: that is how a draft learns the person's voice.

## Markup

```html
<section class="pane post-kit" data-post-kit>
  <h2 id="sec-post" data-brief-anchor="sec-post"><span class="n">01</span> Post it</h2>
  <figure id="fig-post-film" data-brief-anchor="fig-post-film">
    <video controls preload="metadata" src="../film.mp4" poster="film.poster.jpg"></video>
    <div class="post-acts">
      <button class="gel" data-post-drag="/abs/path/film.mp4">⇱ drag into X</button>
      <button class="gel" data-post-path="/abs/path/film.mp4">⧉ path</button>
    </div>
    <figcaption><b>4:37, curved 16:9.</b></figcaption>
  </figure>
  <figure id="fig-post-a" data-brief-anchor="fig-post-a" class="post-card" data-post-card data-post-limit="280">
    <figcaption><b>a) The post</b></figcaption>
    <div class="post-text" data-post-text>AI | Evening News
No data retention woes.</div>
    <div class="post-acts"><button class="gel" data-post-copy="the post">⧉ Copy the post</button><span class="post-count"></span></div>
  </figure>
  <figure id="fig-post-b" data-brief-anchor="fig-post-b" class="post-card" data-post-card>
    <figcaption><b>b) The follow-up</b>, as a reply under the post</figcaption>
    <div class="post-text" data-post-text>…</div>
    <div class="post-acts"><button class="gel" data-post-copy="the follow-up">⧉ Copy the follow-up</button><span class="post-count"></span></div>
  </figure>
</section>
```

`brief.py html` inlines `assets/post-kit.js` whenever the source has `data-post-kit`. Each figure takes a note, as every figure does. Escape the text you put in `data-post-text`; it is copied exactly as shown, with leading blank lines and trailing space trimmed.

## The drag

A web page cannot put a real file into a drag; only a drag that starts outside the browser can. So **⇱ drag** asks a local helper to open a small native window holding the file at the pointer, and the person drags from there. The page names the helper in a script it loads **from a sidecar file next to it, which is never committed**, because the token in it is what stops other web pages from asking the helper for files:

```html
<head>… <script src=".post-drag.js"></script><!--BRIEF:head--></head>
```

```js
window.POST_DRAG = { port: 8779, token: "…", start: "systemctl --user start cinema-drag" };
```

The helper answers `GET http://127.0.0.1:<port>/drag?t=<token>&p=<absolute path>` and refuses any other host, a wrong token, or a path outside the places it serves. Cinema Delight's is `tools/dragd.py`. With no sidecar (the page was mailed, or opened on another machine), ⇱ copies the path instead and says so. The drop is always the person's; nothing here uploads or posts.

## Checks

- `brief.py check` and the glass gate, as for any brief. A sidecar script loaded by a relative path is not a network load.
- `node tests/browser.mjs page.html`: the copy buttons, the drag button and the counter sit inside figures that take notes, and nothing overflows at pane or phone width.
- Read both texts as they will be posted. The post fits 280 weighted characters; the follow-up's links open.
