# Agent identity across wake — status

**Difficulty: 6/10** — identity decides where one agent's writes land; wrong for days without anyone noticing, and it sits beside the Threshing Floor's write gate. One combined plan page and one approval.

Plan page: `reports/2026-11-02-agent-identity-across-wake.html` (decision brief, five asks).

| Gate | State |
|---|---|
| Combined plan | approved 2026-11-02 ("Awesome", read as all five asks; recorded as a call) |
| Slice 1 · self never named, plus pane names | MERGED to dev/0.5.0 (PR 1256, 935bb453) |
| Slice 2 · others by conversation | MERGED via consolidation PR 1268 |
| Slice 3 · old numbers told where it went, woken agent told | MERGED via 1268 |
| Follow-up · wakes kept across a window swap | MERGED (PR 1269, dbc3c60c); LIVE in td-dbc3c60c |
| Slice 4 · asleep agents stay agents (#1160) | MERGED via 1268 |

Closing brief: `reports/2026-11-02-agent-identity-built.html` (two calls asked: the name's separator, and whether wakes survive a window swap, issue 1261).

Judgement calls: `reports/2026-11-02-agent-identity.calls.json` (posture standard; Jev read the slot, agent overruled where a house rule decides).

## Pane names (added 2026-11-02)
Parker: "is there a central consolidated map of which agent pane number belongs to which process and PROJECT > tab -> title? … they never tell a HUMAN pane 33". Built inside slice 1: `list_panes` carries `name` from the Threshing Floor's `PaneName` (one source), every own-pane answer says the name, and the launch briefing's NAMING PANES paragraph tells agents to use it.

## The finding (2026-11-02)
An agent that slept overnight (conversation 0471ff3a) woke at 10:08:57 in a fresh pane: `wake_sleeper_as` (main.rs) builds a new pane, so pane 242 → 256 and shell pid 2346649 → 2073070. `present_surface` requires a `pid`, so the agent's remembered pid failed with "no pane with pid". The seat, note, name and document are carried (`presentation()`); bench and handovers rebuild from the conversation record. Cross-agent verbs (`prompt_agent`, `ask_agent`, `pane_events`, `leave_note` on another pane) also address panes by pid.

Post-hoc score: 6/10 held. The plan was approved in one word and nothing in it changed; the surprises were outside the code (a dependency advisory and a hash table reddening every dev PR, and GitHub closing a stacked PR when its base branch was deleted).
