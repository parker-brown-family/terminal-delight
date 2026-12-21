# Reaching a saved session that is not the newest (issue 196)

Grade 5/10: one new section in an existing page, built from rows and a button that page already
draws; the one subtle part is telling a session nobody is showing from one another window holds.
Cheap to undo (delete the section). That buys one plan, and Parker has handed the gates to the
agent (2026-12-14), so each gate below is decided by the agent and recorded in `00-status.md`.

## Product

The problem, in the issue's words: a cold launch opens the newest free session and says nothing
about the others; the only way to the second-newest is typing `TD_SESSION=7 terminal-delight`.

What a person gets: Settings › Environments, which already lists each far machine's sessions with
an **Open here ↗** button, gains a **This machine** section listing every session on this machine
except the one this window shows. Each row says what the session is (running with no window,
saved and not running, open in another window, or a host that does not answer), how many panes it
held, when it was last saved and the workspace it was saved on. A session nobody is showing has
an **Open ↗** button that starts a new window on it. With no other sessions, the section says so
(an affordance hidden at zero is never found).

Measure: with two or more saved sessions and none live, a person can open any of them from the
UI with no environment variable.

Left for Parker (a taste call, per "Mock, then spec"): a first-paint strip that names the other
sessions at launch. The issue's sketch draws one; it is a new visual surface, so it waits for him
to choose among drawn variants. Until then the launch does not announce them; the page lists them.

## Architecture

- `instance.rs` (pure, std-only): `other_sessions_in(config, current, here, hosts, probe)` joins
  the saved files (`scan_sessions`, ranked by `rank`, the launch's own order) with the live host
  sockets, drops `current`, and classifies each by its host probe. No lock is taken and nothing is
  written: listing must never claim a session. `other_sessions()` supplies the real config dir,
  key, workspace, sockets and probe.
- `far_floor_view.rs`: the poller that already refreshes the far machines while the page is open
  also refreshes this list, on the background executor (a probe can take 250 ms per host), at
  most every 15 s. The page reads what is stored.
- Opening: the same detached spawn as **Open here**, but `terminal-delight` with
  `TD_SESSION=<id>` and the window-identity variables scrubbed. The new window then takes the
  explicit route `resolve_hosted_in` already has: attach to a live host, or start one. A session
  shown in another window has no button (a second window would share its panes).
- Security surface: none new. The spawn runs our own executable with an id read from our own
  config or runtime directory; ids pass through `sanitize_key`'s alphabet check before use.

## Program design

- `instance::SessionState { Idle, Saved, InWindow, Unreachable }`, `instance::OtherSession { id,
  saved: Option<SystemTime>, panes: Option<usize>, workspace: Option<String>, state }`,
  `OtherSession::openable()`.
- `instance::open_session_command(exe, id) -> Command`.
- Tests: `other_sessions_lists_every_session_but_this_one_in_launch_order`,
  `other_sessions_says_which_ones_a_window_holds`, `a_live_host_with_no_file_is_listed`,
  `opening_a_session_names_it_and_sheds_this_windows_identity`, plus a page test that the
  Environments page draws a row and an open button for an idle session and none for one in a window.

## Slices

1. The pure listing and the command, with their tests.
2. The poller refresh and the page section, with strings in every language, and the page test.
