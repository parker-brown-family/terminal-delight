# The site to Halo's standard

## What a reader gets

One site instead of three. The overview (`info.html`), the docs (`docsite/`) and the Omarchy page (`omarchy.html`) carry the same header, the same rail, the same theme and the same keys, and say what 0.5.6 does.

Measured before: header and rail targets under 44 px on a phone were 19, 18 and 22 on the three pages, against 1 on Halo; none of them faded between pages; the overview offered 0.5.5 and marked two finished docs pages "soon"; the Omarchy page said there were five MCP tools (there are 25) and that nothing types into an agent.

## Decisions, each made by the agent

| Decision | Passed over | To undo |
|---|---|---|
| The docs' shell (`docs.css`, `docs.js`) becomes the site's, and the other two pages move onto it | a fourth stylesheet over all three | revert the page's commit |
| Halo's materials and behaviour; Terminal Delight's own typefaces and wordmark | Federo and Plex, which are Head Waters' | swap `--mono` and `--sans` |
| Text holds still and sharp: the blur that rolled blocks into focus is gone | keeping it, gentler | restore the choreography block in `docs.js` |
| The Omarchy page keeps changing theme as you scroll, because that is its argument | one theme per visit, as the docs | the follow switch |
| Its floating theme dock goes; the header's theme button does that job on every page | two pickers | revert |
| It scrolls the docs' pane and not the window, so it gets the tube, the rail and the same checks as every other page | a second way of scrolling, for one page | revert |
| A photograph of the app leads the docs, the overview and the README; the drawn window moves down to Glass, where its theme buttons are | the drawing first | swap two blocks |
| The side panel gets a docs page of its own | a table row | delete the page |
| Kiosk search opens the docs' search | a copied index, which would drift | none needed |

## Rules it is held to

The `web-ux` skill: H1, H2, F4, O1 to O4, K1 to K6, K8, M0 to M3b, L1 to L3, D5. Every existing check in `verify-site.mjs` and `verify-kiosks.mjs` still passes, or its change is argued in the commit.
