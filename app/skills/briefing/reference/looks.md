# When the Choice Is a Look

How something should look, move or feel cannot be picked from a description. Build the thing on the page and let the reader work it.

Parker, 2026-12-17, on the page this comes from: *"That was an awesome document."* He had said "let's workshop it" about how the cards in an app should look. His reading clock shows 12 seconds on the live preview and 17 to 24 on each choice, and all three picks came back in one message. The app was built from them the same hour.

## What the page did

1. **His own content, live, first.** The opening figure was the app's real screen, with the lines from the chart he had just been looking at, its real fonts and its real colours. He was judging his own screen, with nothing to imagine.
2. **The buttons worked.** Pressing Yes turned a question into an answered one, so he saw the change between two states as well as the states. A still cannot show that.
3. **The current look was one of the switches.** "As it is now" sat beside the proposals, copied faithfully. The comparison is only fair if the old one is right: check it against a screenshot, down to the labels.
4. **One switch for each open question, and a slider for how strong.** Every combination could be tried, in light and in dark. A line above the switches said they change only the preview.
5. **Then one choice per section, each option drawn.** Two or three options, the same content in each, one line on what it is and one honest cost ("with five lines it becomes a lot of red"). One recommended. Every idea he had named was there by name, so he could see his own words answered.
6. **Two minutes to read, and it said nothing had changed yet.**

## What it got wrong

The last section held a knock-on effect (section names would lose their red) in words alone. He scrolled past it in under a second. **Put a knock-on in the picture and in the option card that causes it**, and say it again in the reply when you build. A section with nothing to look at, after the last choice, is not read.

## How to build it

One custom element draws the thing, and every copy on the page is that element with different attributes: the live one at the top and a still one in each option card. The pictures then cannot drift from the demo, and a correction lands everywhere.

```html
<figure id="fig-try" data-brief-anchor="fig-try">
  <div id="demo-bar"><small>These change only the preview</small>
    <button type="button" data-set="look" data-v="now" aria-pressed="false">As it is now</button>
    <button type="button" data-set="look" data-v="lamp" aria-pressed="true">Lamp</button>
  </div>
  <my-demo id="demo" look="lamp" scheme="dark"></my-demo>
  <figcaption><b>A claim about the look the reader can argue with.</b></figcaption>
</figure>

<div class="option" data-rec><h4>Lamp</h4><p>What it is, and what it costs.</p>
  <my-demo still aria-hidden="true" look="lamp" part="cards"></my-demo></div>
```

```js
class MyDemo extends HTMLElement {
  static observedAttributes = ['look', 'scheme', 'part', 'strength'];
  connectedCallback() { if (!this.shadowRoot) { this.attachShadow({ mode: 'open' }); this.start(); } }
  attributeChangedCallback() { if (this.shadowRoot) this.draw(); }
  start() { this.state = { answered: false }; this.draw(); }   // "Start over" calls this
  draw() { /* the app's real markup and tokens, from this.state and the attributes */ }
}
customElements.define('my-demo', MyDemo);
```

- **The shadow root keeps the two designs apart.** The page's glass cannot leak into the app's look, or the app's into the page ([`web-ux`](../../web-ux/SKILL.md), section 9). Declare the app's fonts in the page itself: a font face inside a shadow root is ignored.
- **Copies in option cards take no clicks** (`pointer-events: none`, buttons out of the tab order), so a press anywhere on the card is the pick.
- **Lay the copy out by its own width** with a container query. An option card is narrower than the figure, and a look that says "names down the side" must still show them there.
- **Use the app's real words.** Made-up test content is fine; real client content never goes in a page.
- A value the page cannot save, such as the slider, says so: ask the reader to tell you the number.

Test it before handing it over, headless: press every button and read the result back, switch every setting, pick a card and see the note count change, and look at both schemes. Then say plainly where it was drawn. A browser is not the device.
