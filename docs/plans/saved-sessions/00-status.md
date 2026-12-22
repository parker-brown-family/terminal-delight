# Status: saved sessions (issue 196)

Grade: 5/10: one section on an existing page; the subtle part is free versus held. One plan.
Stage: done; pull request open, not merged
Turned out to be: 5/10 was right. The review found five real holes, all in the seam between listing and opening (stale state, a host-less window, a scratch window), none in the page itself.

- [x] 1 grade
- [x] 2 tracer round: slice 1's tests are the tracer (listing, command); the page test closes the loop
- [x] 3-6 one plan (plan.md): decided by the agent, 2026-12-21
- [x] 7 second opinion: one Codex round (gpt-6.1-sol) on the diff, at the end (decided by the agent: one round, to spend once). Five findings, all fixed.
- [x] 8 build
  - [x] slice 1: listing and command
  - [x] slice 2: poller and page-landing kick, page section, strings, page test
- [x] 9 reviews: the Codex round covered both; no new security surface (our own executable, an id from our own directories, passed as an environment value)
- [x] 10 completion: the pull request body

## Decisions made by the agent
- Home is Settings › Environments, beside the far machines' sessions, because that page already lists sessions with an open button; no new look.
- The first-paint strip at launch is left to Parker: a new visual surface, a taste call.
- A session shown in another window is listed without a button.
- The launch strip is filed as issue 1637 for Parker to choose among drawn variants.
- Opening re-checks the session off the UI thread just before starting the window; a small race remains between that check and the new window attaching, the same one two people launching at once already have.
- The session list stops at 250 pixels and scrolls inside its own box, as the far floor's machine list does, so 75 saved sessions leave the Environments page unscrolled and every one is still reachable. The alternative, the newest few and "and N more", would have put old sessions out of reach again, which is what issue 196 is about.
