# Keep warm — status

**Grade: 6 of 10.** It types into a live agent on a timer, the thing the security doc removed in October; a wrong reading of the screen answers a dialog, and that can go unnoticed overnight. One combined plan page, one approval.

- **Stage:** built — plan approved 2026-12-04 ("go ahead and build"); branch `feat/keep-warm` (worktree `~/Work/td-keep-warm/td`), PR #1555 into `dev/0.5.6`; build brief `02-built.html`.
- **Asked by Parker, 2026-12-04:** a right-click "Keep warm" row on a Claude pane, off by default, 2/4/8/16/24 h; Terminal Delight pings the agent five minutes before the cache goes cold, minding rest and sleep. Same day: assess the wake guard the cold-thread brief proposed for Claude Code; his preference is Terminal Delight.
- **Plan in one line:** one cache clock per Claude pane, read from its transcript (last call, 1 h or 5 m cache life, tokens held); keep-warm pings through `prompt.rs`'s guarded path at 55 min; the wake guard is the clock's price on a cold pane's header.
- **5-minute cache:** API default (writes 1.25×); Claude Code uses 1 h (2×) and falls back to 5 m in overage. 0 of 172,885 cache-writing calls here in 30 days were 5 m (scan 2026-12-04). Keep-warm stops on 5 m.
- **Placement (chosen by Parker's notes, 2026-12-04):** a chip on the LEFT of the pane header; a left click opens the same keep-warm rows with the cache detail. Tokens only, as Ŧ shorthand (Ŧ250k), never dollars. Built. Wall row not built; list_panes `cache` field built.
- **Calls made (open, listed in `02-built.html` section 4):** length from the click; **read-only/off-limits panes are refused (changed from the plan)**; asleep panes cannot be switched on; a cold pane can be armed; rest allowed, sleep refused; saved across window restarts until expiry; any miss stops it with a reason; the ping asks for "warm".
- **Unproved:** a live overnight ping into a real Claude session.
- **Builds from:** `origin/dev/0.5.6`.
- **Post-hoc grade:** 6 held — one approval, notes changed placement and units, no gate bought nothing.
