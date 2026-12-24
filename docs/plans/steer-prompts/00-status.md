# Status: steer prompts

Grade: 6/10 — types into another agent's live turn, past rules written to stop exactly that; cheap to revert, but a wrong rule could interleave two pastes or type over a person. One plan.
Stage: 10 completion brief (the pull request)
Turned out to be: 6/10 was right. The one cross-provider review found two scheduling defects the plan had not seen. Both were found in the program design, not the product.

- [x] 1 grade
- [x] 2 tracer round — none against live panes (the orchestrator forbids prompting live panes); the book's unit tests are the thinnest real path, and Claude Code's transcript format for a mid-turn message was read from a real transcript (`queued_command` attachment)
- [x] 3–6 one plan, [plan.md](plan.md) — decided by the agent, 2026-12-21 (gates handed to agents by Parker, 2026-12-14)
- [x] 7 second opinion — folded into one cross-provider review of the diff (Codex, gpt-6.1-sol, 2026-12-21): two findings, both fixed with tests
- [x] 8 build
  - [x] slice 1 — the book
  - [x] slice 2 — the wire and the docs
  - [x] review fixes — a typed steer holds no later steer back; a steer behind the head types only into a running turn and never wakes the worker
- [x] 9 reviews — the same cross-provider round read the change as an attacker would (typing over a person, two pastes, a double Enter) and as a colleague would
- [x] merger's finding, 2026-12-21 — a steer could be pasted into a permission prompt under an old status row; it is now typed only on proof of a running turn (`hud::turn_is_running`), and a question outranks every other reading (`Seen::of_screen`)
- [x] 10 completion brief — the pull request body

## For a fresh session

Proven against the code only; no live pane was prompted (the orchestrator's rule). Whether a steer pasted into a working Codex pane is taken at its next tool call is believed, not measured. For Claude Code, the transcript form (`queued_command` attachment) was read from a real transcript on this machine.
