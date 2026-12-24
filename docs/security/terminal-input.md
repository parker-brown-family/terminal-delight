# What can put bytes into a terminal

Terminal Delight owns a pty per pane. Anything that writes to that pty is typing into your shell,
and in an agent pane it is typing into a live conversation with a model that will act on it.

**The rule this repository holds: TD never types into a running terminal on its own initiative.**
Every byte that reaches the pty of a pane you are already using originates from a key you pressed, a
pointer gesture you made (a scroll, a ▲/▼ click, a context-menu paste, a ↪ in a brief's notes
bar), the terminal protocol answering the program running in the pane, a prompt another agent
sent along a line you drew at `prompt` in the Threshing Floor (row #10, since 0.5 development), or
your own notes, when you send them in the page reader Hotiron, in a window where you switched
that on (row #10, since 0.5.6 development; see *A person's notes from Hotiron*). No timer, plugin or notification callback can put text in front of an agent that
is already running, and the one MCP verb that can, `prompt_agent`, reaches only an agent whose
person drew that line, by the rules in *A prompt from another agent*.

One qualification, stated here rather than buried, because the unqualified sentence is not true:
**opening a new pane can carry a command line into it** — the control socket's `adopt` verb, the
`TD_SEED_RESUME` launch variable, and session restore all land on site #8, and one shipped plugin
puts that verb in front of agents. What none of them can do is reach a pane that already exists,
because none of the requests can name one. See *The one to keep an eye on*.

This page enumerates every write path so that claim is checkable rather than asserted.

---

## The enumeration

There is one primitive — `session.notifier.notify(bytes)` in `app/src/pane.rs`. Every call site,
audited 2026-09-08:

| # | Site | Enclosing function | What initiates it | Class |
|---|---|---|---|---|
| 1 | `pane.rs` | `send` | the key handler, `terminal_key`, for the key pressed — or, for Backspace or Delete over a selection on the line being typed, the arrow keys and DELs that erase it (`erase_selection_keys`); the cut keybinding, `cut_selection`, the same erase; and `run_line`, for the launch panel's recipe or fresh-shell TD skills setup described below | keystroke + pointer + new-shell setup |
| 2 | `pane.rs` | `handle_term_event` → `TermEvent::PtyWrite` and `TermEvent::ColorRequest` | the program in the pane asking the terminal a question (cursor reports, device attributes, the colour of a palette slot) | protocol reply |
| 3 | `pane.rs` | `render` | focus in/out, `\x1b[I` / `\x1b[O`, only when the program set `FOCUS_IN_OUT` | protocol reply |
| 4 | `pane.rs` | `scroll_by_wheel` ×2 | mouse wheel over an alt-screen program, translated to arrow keys | pointer |
| 5 | `pane.rs` | `cut_selection` | the cut keybinding — since 2026-10-16 its erase goes through `send` (#1), and it has no write of its own | keystroke |
| 6 | `pane.rs` | `paste_text` | the paste keybinding and the right-click context menu's *Paste* row, through `paste_clipboard`; and a file dropped on the terminal face, whose path it pastes (`bench_drop`). The bytes are `paste_bytes`'s: every control character but newline, carriage return and tab is taken out first, so a clipboard carrying `ESC[201~` cannot close the bracket and have what follows read as keys | keystroke + pointer |
| 7 | `pane.rs` | `seek_agent_prompt` | `alt+↑` / `alt+↓` **and the ▲/▼ header buttons** — walks an alt-screen agent's own scrollback with synthetic wheel notches, or PageUp/PageDown when the program has not asked for mouse reports; a bounded async walk, see below | keystroke + pointer |
| 8 | `pane.rs:2471` | `new_restored` | a **freshly spawned** shell is handed its recorded command line — session restore, the dead-agent *resurrect* menu, `ctl adopt --run`, or `TD_SEED_RESUME` at launch | see below |
| 9 | `pane.rs` | `send_notes` | a press on **↪** in a brief's notes bar, or its chord **ctrl+shift+enter** over the square while the button is drawn — the brief's notes map, pasted into the prompt of the agent pane the brief sits beside, bracketed and **never followed by Enter**; on the bench face it goes into the composer instead and writes nothing here; see below | pointer + keystroke |
| 11 | `pane.rs` | `nudge_program` | scroll mode (`alt+[`) over an alt-screen program: `k`/`j` a line, `u`/`d` half a screen, sent as synthetic wheel notches, or one PageUp/PageDown when the program has not asked for mouse reports; one write per keypress, see below | keystroke |
| 10 | `pane.rs` | `type_prompt` | **another agent**, along a line a person drew at `prompt` in the Threshing Floor: `prompt_agent` over MCP, typed by `Workspace::prompt_tick` when `prompt.rs` decides. One bracketed paste of the cleaned words, then one carriage return after the paste shows at the worker's own prompt; see below. **Or keep warm**, a person's switch on that one Claude pane, for at most 24 hours: the same book, the same tick, the same proofs; see *Keep warm* below. **Or Hotiron**, the page reader, with notes its person wrote and sent there, in a window where they switched it on: the same book again; see *A person's notes from Hotiron* below | agent, keep warm or Hotiron, under a person's grant |

The editing keys share site #1. Shift+Backspace sends backward-word deletion;
Ctrl+Shift+Backspace computes the entire current logical line, including soft wraps, and walks
the caret before sending DELs. Ctrl+Shift+Alt+Backspace sends beginning-of-input then kill-to-end
for a Readline-compatible shell or agent input. The workbench composer applies these edits to
its local draft, with undo. None submits input, sends an interrupt or clears terminal history.
Mouse selections and Shift+Arrow selections can cross soft wraps. A selected range crossing
literal newlines must include the caret's row; a range entirely in unrelated history is not
expanded into an edit. The existing scrolled-view and non-agent alternate-screen guards remain.

`send` is the only site that composes bytes from a keystroke. The key handler, cut keybinding and
`run_line` reach it. `run_line` carries the launch panel's recipe or TD skills setup into a newly
created shell. Everything
else is the terminal answering its own program (#2, #3), a pointer gesture the person made (#4, #6,
#7, #9), site #8 handing a command line to a shell it just spawned, or site #10 typing a prompt
another agent sent. Fresh-shell setup through #1, #8 and #10 can start without a keystroke. #10
starts only along a line a person drew, for that pair of panes, under the keep warm a person
switched on for that one pane, or from Hotiron in a window where a person switched that on.

The skills bridge reaches a shell through the environment its host spawns it with, and no window
types setup into a shell. A window attached to a host that predates the bridge therefore gets
shells without it until that host restarts. `activate.bash` stays on disk for a person who wants
those shells covered from their own startup file. It defines command functions while retaining
personal aliases and functions. TD edits no shell startup file or provider configuration, and
nothing in TD runs the script.

**`mcp.rs` and `plugins.rs` reach none of them but #10, and `mcp.rs` reaches that only by asking
the window.** `prompt_agent` carries no bytes: it names a pane and some words, and the window
decides whether, when and how they are typed (*A prompt from another agent*, below). Apart from
it, the MCP tool surface changes appearance —
brightness, contrast, warp, text size — reads pane state, posts a sticky note, declares a
deliverable, puts work objects on a pane's workbench and opens a document beside its caller; the
twelve tools are `list_panes`, `pane_events`, `get_pane_config`, `set_pane_config`, `leave_note`,
`declare_deliverable`, `present_surface`, `engineering_state`, `surface_catalogue`, `grep`,
`document_notes` and `open_document`, beside the protocol's own `ping`. `document_notes` reads the
notes a person left on the brief beside the calling agent, from the same report `ctl doc notes`
prints, and writes nothing. `open_document` changes the layout of the caller's own tab and nothing
else: a document pane it splits off gets a fresh shell with no command line — `PaneRestore` with no
`resume`, so site #8 has nothing to type; a fresh Bash shell can still receive the TD-owned skills
setup above — exactly as a Ctrl+Alt+click's does, and it takes no pane
argument, so it cannot reach another agent's. There is no other input verb, by design, and this
audit confirmed it rather than taking the docs' word for it. The plugin *host* launches plugin MCP servers
over stdio and never holds a `Session`.

**`ctl.rs` reaches exactly one — site #8, and only by making a new pane.** `ctl adopt --cwd X --run
"<cmd>"` travels `AdoptReq` → `Workspace::queue_adopt` → `drain_pending_adopts` → `adopt_pane` →
`make_pane_restored` → `new_restored`, and the command line lands in a shell that did not exist a
moment earlier. It is what `scripts/td-send` uses to migrate a desktop tile into TD. The bound that
makes this acceptable is structural, not a promise: `adopt` has no pane argument, so there is no
expressible request that writes into a session already running. The socket itself lives in a
`0700` directory keyed to the owning pid, so the caller is already this user — and a process running
as this user can execute commands without asking a terminal emulator to do it.

**Since 2026-11-30, `ctl request-tab` reaches site #8 only through a person.** The fence refuses
`adopt` on every live window, so a launcher outside the window asks instead: `request-tab
{"cwd","run","from"}` travels `TabRequestReq` → `Workspace::queue_tab_request`, which only stores it
and draws it as a question. The tab is made by `answer_tab_request` → `adopt_pane`, and the only
callers of that are the card's own buttons and its Enter and Esc in the capture phase
(`tab_request_key`), which `access::tests::no_agent_facing_surface_can_answer_an_ask` keeps out of
`ctl.rs` and `mcp.rs`. What is shown is what runs: a payload with a control character or a command
over 400 characters is refused, not tidied, a second request never replaces the one on screen, and
Enter answers only after 600 ms, so a return already on its way to a shell cannot answer a question
that appeared under it.

**Since 2026-12-15, one press outside the window counts: the one made in the desktop shell.** A card
dropped on the Do Everything Strap was already a person saying open this, and the question asked them
to say it again. `request-tab` with `"pressed": "<who>:<code>"` makes the window check two things
itself, in `DesktopPress::of` (`app/src/desktop_press.rs`). First, who is connected (`SO_PEERCRED`,
then `/proc`): the caller must have been started by the Omarchy shell, the root-owned
`/usr/bin/quickshell` running `/usr/share/omarchy/shell`, at most three processes above, all of one
user and on the shell's own terminal. Then it asks that shell, by pid, whether `<who>` made `<code>`
for a press, and only a `yes` opens the tab: `Workspace::queue_tab_press` → `open_requested_tab` →
`adopt_pane`. The proof is a type whose only maker is that check, so a path that skips it does not
compile. Anything unread, unplaced, late or unconfirmed is not a press and gets the question.

The first check alone was not enough. Omarchy's menu runs the command it is given over IPC, so an
agent can have the shell start a caller for it; the review that found this is why the second exists.
Checking a pid is what the fence refuses to do, and it is sound here because it fails the other way:
the fence would have had to trust every caller it could not place, and an agent behind a shared daemon
is one. What this does not stop is a program that moves the real pointer or rewrites a shell plugin.
Either could also answer the question on screen, or run a command without asking a terminal emulator.

**Since 2026-12-17, `ctl`'s socket takes one line that ends as typed words, `deliver`, and only from
Hotiron.** It is no way round the fence: a caller that is not Hotiron is turned away before
its words are read, on a scripted window too, and what gets through goes to the prompt book and is
typed at row #10. Its companion `show-agent`, behind the same proofs, brings a pane to the front and
types nothing, and `agent-state` (since 2026-12-17 as well) only reads. See *A person's notes from Hotiron*.

**Corrected 2026-10-15: the socket also reaches an agent that is already running — through its
bench.** `ctl bench say`, `ctl bench choose`, `ctl bench submit` and `ctl bench click` are the
workbench's own gestures driven from outside (`click` presses whatever is under the point, pause and
end agent included), and they land in `app/src/pane/bench.rs` (`bench_deliver`, `bench_keystroke`,
`dial_answer`), which this file's audit does not count because it scans `pane.rs` and `app/src/pane/doc.rs`.
Those writes have their own scan, `every_bench_write_goes_through_the_gate`, and their own bounds:
the pane must be on screen with an agent in it, a picker the dial raised holds them back, and a
line arrives prefixed `[workbench:<tag>]`, so the agent can tell its own person's line from anyone
else's. (`ctl bench type` only fills the composer and writes nothing to the terminal.) So the
sentence above is true of `adopt` and not of the socket: any process running as you can put a line
in front of an agent on screen, the bench's way. **Since 0.5 development a pane marked off-limits
or read-only (`docs/mcp.md`) takes none of them:** the bench verbs skip it when they pick a pane
(`main.rs`, with `v.agent_access.takes_writes()` in each write picker), and a synthetic click or
hover is refused again at dispatch (`app/src/pane/bench.rs`), so a pane whose position changed after the
pick still takes nothing.

**The Threshing Floor's asks add no way in.** `ask_agent` answers from what the window already shows, and
writes nothing anywhere. A copy (`ask_agent` with `copy`) is a new process, started by the window
with its own stdin pipe; the question goes down that pipe, and the asked agent's terminal and
conversation are never touched (`app/src/askcopy.rs`). The only line typed into anybody's terminal
is the rail's answer to the asking agent after a person presses Yes or No: the same signed bench
line `request_access` answers have always used. A copy finishing types nothing: that line would be
signed as the person's, and no person acted.

**And a plugin this repository ships puts that verb in front of agents.** `plugins/td-send/`
declares `pull_workspace` and describes itself as "the ⇄ desk-consolidation verbs td-send
runs, **exposed to agents**"; it shells out to `scripts/td-send`, which sends the `adopt`
line. So the honest statement is not "no plugin can cause TD to type". It is that the only thing any
caller can cause is a **new pane running a command**, because that is the only shape the socket can
express. An agent that calls `pull_workspace` gets a tile migrated into a fresh tab. It does not get
a byte into the pane it is living in, or into any other pane already running.

---

## What was removed, and why

**Cache keepalive.** It typed a message into an idle agent's prompt before the model's prompt cache
expired, then pressed Enter for you: 💤 on the tab at 50 minutes, the message staged at 55, a
desktop notification, auto-send at 57. It existed because a cold return re-writes the whole
conversation at 2.0× input instead of reading it at 0.1×, which measured at roughly $230 of
avoidable spend across thirty days on one machine.

It was gated behind `TD_KEEPALIVE` and off by default. It is still gone, and the gate is not a
defence: an open-source project is read as source, and a feature that synthesises keystrokes into a
live agent session is a finding whether or not a default enables it. A sibling plugin was flagged in
security review for the same shape.

The feature's own source recorded the failure mode plainly, having already hit it once:

> its runtime reported a pane as idle and ready to receive input while Claude Code was sitting on
> its "Do you trust the files in this folder?" dialog, because a status describes the agent PROCESS,
> not the screen. Enter there answers the dialog.

The mitigation that followed — look at the grid and confirm the typed text is still visible before
pressing Enter — narrowed the window without closing it. A heuristic that reads a screen cannot be
made safe enough to press Enter on somebody's behalf, and the correct amount of automated Enter in
a terminal emulator is none.

Removed with it, because neither has any meaning without it: the AWAY campfire (🔥/🌙 in the menu
bar, whose entire readout was *whether we are typing into your terminals*) and the 💤 drowsy tab
badge.

---

## Deliberately cleared, with the reason

These look like the concern and are not. Recorded so the next reader does not re-raise them.

- **Protocol replies (#2, #3).** A terminal that cannot answer a device-attributes query is broken.
  These bytes are responses to the program in the pane, never composed by TD.
- **Wheel-to-arrows (#4).** Standard behaviour for alt-screen programs; the human moved the wheel.
- **`seek_agent_prompt` (#7).** Walks an alt-screen agent's own scrollback. Two byte shapes, and the
  bound belongs to the shape, not to the walk: when the program holds the mouse it sends synthetic
  wheel notches (SGR `\x1b[<64;1;1M` or the X10 form) up to **400** steps, one row each; when the
  program never asked for mouse reports it falls back to PageUp/PageDown, capped at **24**, because
  each of those is half a screen. Arrows are deliberately not used — Claude Code binds ↑/↓ to prompt
  history, so an arrow would rewrite the composer instead of scrolling.

  It is the one write that outlives the gesture that started it: a detached `cx.spawn` loop that
  waits for a repaint between steps, so a single press can keep writing for tens of seconds. It
  stops early on three unchanged frames or when a human prompt scrolls into view. Synthetic,
  bounded, navigational, started by a keypress **or a click on ▲/▼** — it moves the view, not the
  cursor in a prompt.
- **Scroll mode's nudge (#11).** The keyboard twin of wheel-to-arrows (#4) and of #7's byte shapes:
  a key pressed in scroll mode over a full-screen program asks it to scroll its own history, because
  on the alternate screen the terminal has none to move. The same two shapes as #7 — wheel notches
  when the program holds the mouse, else PageUp/PageDown — and never arrows, for #7's reason. One
  write per keypress, made inside the key handler and not in a loop: a line is one notch, a page
  is half the screen's rows of notches. Navigational only; it never types into a prompt.
- **↪ send to agent (#9).** The one write that lands in a pane other than the one the gesture was
  made on: ↪ sits in the notes bar of a brief, and the workspace routes the press to the agent pane
  that brief sits beside — the pane a floating square is over, the pane a split was opened beside,
  else the nearest agent pane in the same tab, named on the button when there is more than one.
  Three things bound it, each held by a test in `pane.rs`. It is a paste and never a submission:
  the map goes in bracketed, with every control character but newline and tab taken out first, so
  it carries no carriage return and no ESC that could close the bracket early; a prompt that has
  not asked for bracketed paste gets nothing, because there every newline would be an Enter. It is
  reachable only from the press: `send_notes` has one caller, the handler of the event the notes
  bar raises, and no socket or MCP verb reaches it. The chord raises that same event from the
  document's own key handler, and `keylayer` gives it to the square only while the square draws
  the button, so it is the same gesture on the other hand. And it goes nowhere the person cannot see: the
  target must be an agent showing its terminal face, and the bar says where the notes landed. The
  person reads them in the prompt and presses Enter. An agent showing its **bench** face — where a
  brief opened from a bench card sits — takes the map into the bench's composer instead, as a draft:
  that branch writes nothing to the terminal, and the composer's own send (`bench_deliver` in
  `app/src/pane/bench.rs`, the bench's one road to the terminal) is the write, made when the person makes
  it. A pane showing a document takes nothing. Unsaved notes are sent as shown and saved into
  the file by the same press (a write to the file, not to a terminal; the button reads "save &
  send" while there is something to save); where the file cannot take a save, the bar says how
  many went that the file does not hold. Where the button is
  drawn is checked live, without pressing it, by `scripts/doc-send-check.sh`: absent over a shell,
  present over an agent and on a split opened beside one, and a stand-in agent's stdin empty after.
- **The MCP server.** `set_pane_config` stores numbers for appearance. No verb writes to a pty;
  `prompt_agent` asks the window to, and is row #10, with its own section above. This audit
  confirmed the docs' claim rather than repeating it.

`td-send` used to sit in this list. It does not clear: it reaches site #8 over the control socket,
and it is written up in the next section instead.

---

## A prompt from another agent

**Row #10 is the one write another agent can start, and a person opens it.** Parker, 2026-10-27:
*"the coordinating or PROMPTING agent NEEDS TO BE ABLE TO PROMPT THE AGENT (via MCP ideally)
INSIDE AND THROUGH terminal delight … The POINT of a managing agent is to TREAT OTHER AGENTS AS
SUB AGENTS!!!"* `prompt_agent` is that: the sender's words typed into the worker's own
conversation as its next turn, and Enter pressed for it.

That is the thing *What was removed, and why* says the correct amount of is none, so the
difference has to be in the mechanism, and it is stated here rather than assumed:

- **A person grants it, pane to pane.** Keepalive typed on TD's own initiative, on a timer, into
  every idle agent. A prompt types only when an agent asks, along a line a person drew from that
  agent's seat to this one at `prompt`. No verb draws a line
  (`only_the_threshing_floor_and_the_rail_draw_lines`); a bypass a person grants on the rail is an
  ask line and never reaches `prompt`; a line drawn before the rung existed is not upgraded; a pane
  marked read-only or off-limits is refused, and refused again at the write (`type_prompt` checks
  `takes_writes`). Erasing the line stops every prompt along it that has not been sent, and the
  line is read again in the second between the paste and Enter, so a line erased then means no
  Enter. An agent
  can ask its person for an ask line (`request_access`); there is nothing it can ask for that ends
  in a prompt line. Parker, 2026-10-27, on why the old rule does not cover this: it *"did not
  consider using a real terminal as a sub agent ... the POINT is that it moves while we are away
  ... this permission is enabled FROM the threshing floor."*
- **Rest is read off the screen, not the process.** Keepalive's failure was a status that described
  the agent process while Claude Code's *"Do you trust the files in this folder?"* dialog was on
  screen. A prompt is pasted only after the screen has shown the agent's own idle
  furniture (`hud::is_at_rest`) for five seconds, look after look, with no turn beginning in
  between (a streaming agent's screen can look at rest between chunks), read before the finish bell, which promotes a screen nobody could read as
  readily as a resting one. A menu with `❯ 1.`, a permission prompt or a question reads as blocked
  (`hud::is_blocked_prompt`) and is never typed into. Nor is a pane its person typed in during the
  last minute, or one showing a picker the workbench's dial raised. These clocks are slow on
  purpose: a coordinator runs while its person is away, so waiting costs seconds and a misread
  costs the hand-off.
- **Enter waits for proof, and is pressed once.** The paste goes first, bracketed, with every control
  character but newline and tab taken out (`prompt::paste`). Enter follows a second later, and only when a row that
  changed on the worker's screen carries this prompt's own number, or the screen holds one more of
  the program's long-paste placeholders than before — a dialog does not echo a paste, so it gives no
  proof, and an earlier prompt's leftover placeholder changing shape is not a new one. A block, an error, the person's
  key or a rest between the paste and Enter means no Enter, and the prompt fails saying where its
  words may be. Words left behind are not cleared: the next prompt is pasted after them, and its
  Enter sends both. A hold on the worker until its person cleared them shipped first and was taken
  out; Parker, 2026-10-27: *"This feels overthunk and over engineered... pasting the next prompt on
  top feels fine to me."* The worst case is one turn carrying two prompts, each with its own
  header. There is no second Enter, whatever the screen does after.
- **The worker can tell who typed it.** The first line names the sending pane and its pid, says a
  person drew the prompt line, and carries the prompt's number.

What it still trusts: a program whose dialog draws the idle furniture *and* echoes a paste in a new
row would have that dialog answered. No agent program this repository reads does both. A prompt
also reaches a pane that is not on screen, which the workbench's lines never do: the header, not the
person's view, says where it came from.

The walk-back, if the trade stops looking worth it, is to keep the paste and never press Enter:
`prompt.rs` stops emitting `Act::Enter`, and a person submits each prompt. That costs the feature
its point and keeps everything else.

## Keep warm: the removed keepalive, brought back under a person's switch

**Keep warm is the cache keepalive above, returned, and saying so is the first line of its
defence.** Parker, 2026-12-04, choosing it with that history in front of him: *"it's security
concern to allow a terminal delay program to access the terminal. And especially while an agent's
running, prompt that agent. But it's something that I'm willing to do because this is for our own
purposes."* What it is for: a conversation he will come back to after hours away, kept warm so the
first question costs a read of the cache rather than a rewrite of all of it.

It types through row #10, never through a write of its own, so everything *A prompt from another
agent* says about when a prompt may be pasted and when Enter may follow holds for it unchanged: rest
read off the screen for five seconds, never a dialog, never a pane its person typed in during the
last minute, Enter only on the paste's own number showing, and once. That is the answer to the
failure keepalive recorded, the trust dialog read as idle. What differs from keepalive, and from an
agent's prompt:

- **One pane, by a person's click, for hours they chose.** Off by default. It is a row of the pane's
  own menu (right-click, or the cache chip on its header), for a Claude Code pane only, for 2, 4, 8,
  16 or 24 hours, and it ends itself at the end of them. No verb, socket line or far machine turns it
  on; `only_a_persons_click_and_a_restore_switch_keep_warm_on` in `keepwarm.rs` lists every line of
  shipped source that does, and the restore is of a choice a person made, dropped once its hours have
  run out. Keepalive ran on every idle agent; this runs on the one a person picked.
- **The pane's access mark still holds.** A pane marked read-only or off-limits cannot be kept warm,
  and `type_prompt` refuses it again at the write. Switching keep warm off, or its hours running out,
  withdraws a ping that has not been typed: the prompt's look reads the switch every time.
- **It must prove itself or stop.** The ping is sent five minutes before the cache's hour runs out.
  The next call's own usage, in the transcript, says whether it read the cache or wrote it again. A
  ping that found the cache cold, one that failed, or one that never reached its pane, ends keep warm
  with the reason on the menu; it does not try again. A pane on the five-minute cache is refused, since
  a ping every four minutes is not keeping anything warm, it is a conversation.
- **It says who sent it.** The ping's first line carries its prompt number, says Terminal Delight sent
  it and not a person or an agent, names when and for how long the person switched it on, and asks for
  the single word `warm`. The record (`askrecord`) logs it as `keep-warm`, with its length and
  fingerprint, never its words.
- **A kept-warm pane may rest but never sleep.** Rest is a freeze the ping thaws. Sleep ends the
  process, and a resumed conversation's first call is not known to find the old cache, so
  `agentrest::may_sleep` refuses with `KeptWarm`.

What it still trusts is what row #10 trusts, and once more: a ping lands in a conversation nobody is
watching, every hour, for as long as the person chose. The walk-back is the same as keepalive's
removal: take the keep-warm rows out of the pane's menu, and nothing else can switch it on.

## A person's notes from Hotiron

Hotiron is a reader for the pages agents make. A person writes notes on a page and sends
them, and the notes become the next turn of the agent that made it. They are sent from another
program's window, so this window cannot see it happen. The question is what it may believe.

**The socket line proves nothing.** Every program this user runs can open the control socket, and
agents are such programs. So two things have to be true, and neither is in the line:

1. **A person switched it on in this window.** Settings, *Sharing & access*, beside the Threshing
   Floor: *Notes from Hotiron*. Off by default. No verb or socket line sets it, on a scripted
   window either (`only_the_settings_switch_lets_the_reader_in` in `reader.rs`). It is kept in the
   session file, as High trust agentic is, and the next launch believes that file.
2. **The Omarchy shell started the caller, as Hotiron.** The window takes the caller's pid from
   the kernel (`SO_PEERCRED`), finds the root-owned shell as its direct parent by the test
   `DesktopPress` uses, and asks that shell, by pid, whether Hotiron's plugin started that very
   process (`quickshell ipc call hotiron started <pid>`). Only a `yes` makes a `ReaderProcess`,
   and the door does not compile without one. A program started by Omarchy's menu has the shell for a
   parent and gets a `no`. A program Hotiron opened is the shell's grandchild and is not asked about.

Past that it is row #10 and everything *A prompt from another agent* says about when a paste and an
Enter may follow holds unchanged. What differs:

- **It names a conversation, not a pane.** The words go to the pane that holds the conversation the page
  came from, followed through a compaction and through sleep. A pane whose conversation is a guess
  gets nothing. The conversation is looked up again every two seconds while the notes wait: another one
  in that pane ends them. Neither the paste nor the Enter goes while it is not known: it cannot be read,
  the last look is older than five seconds, or the agent's process is not the one that was looked at.
- **They wait up to twelve hours,** where an agent's prompt waits ten minutes. The person has closed the
  page and gone, and the agent may be in a long turn. Up to eight sends wait for one agent.
- **A pane marked read-only or off-limits takes nothing,** and the switch turned off stops notes that have not
  been typed, both read again before Enter.
- **The turn says where it came from.** Its first line names Hotiron and says the words are the
  person's. The record (`askrecord`) logs it as `reader`, with its length and fingerprint, never its words.

**`show-agent` is the same door without the words.** A press in Hotiron to go to the agent puts that
conversation's tab and pane in front, puts away a page that covers them, and asks Hyprland to bring this
window forward, as a click on a notification does. It writes nothing to a terminal and wakes nothing. A
document open on that pane stays open, moved off the prompt and shortened if it must be. It
does move the keyboard: what the person types next goes to that agent, unless they were half way
through a note in that document, which keeps its caret. That is why it asks for the same two proofs.

**`agent-state` is the same door again, and it only reads.** Hotiron asks it every few seconds for each
card on its screen, naming the window, the conversation and the pane the page kept. The answer is that
agent's state in a word (`working`, `blocked`, `done`, `idle`, `resting`, `asleep`, `unknown` or `gone`),
when that state began where the window knows (its own freeze, the sleep record, the agent's turn timer),
when the conversation began and last called its model, its program, model and effort, the tokens its
context holds, and its tool while it works. A value nothing measured is `null`, never a zero. It is
reached through `reader_view.rs` (`reader_agent_state`) and writes to no terminal, starts nothing and
wakes nothing: an asleep agent is read from its transcript on disk, once, and the reading is kept until
that file changes.

It still asks for both proofs and the switch, though it types nothing, because what it tells is about
other agents: which conversations this window holds and what each is doing. A caller that is not Hotiron
learns nothing, as with `deliver`. A pane marked read-only or off-limits is still answered for: those marks
say who may type into a pane and which agents may see it, and Hotiron is the person's own reader, asking
after the agent that handed them the page. The walk-back is to take the `agent-state` line out of
`ctl.rs`; Hotiron then shows nothing new on its cards.

A delivery by itself changes nothing on the screen but the agent's own lines. It goes to the terminal's
process and not through the keyboard, so a document that holds the keyboard neither swallows it nor loses it.

**What it does not stop.** The window knows *which program* is calling. It does not know that a
person sent the notes; it takes Hotiron's word for that. So a program that can make the real Hotiron
send, that rewrites Hotiron's files or its plugin, or that runs its own copy of the shell with a plugin of
its own (`scripts/reader-door-check.py` does exactly that, privately) can type into an agent in a window where the
switch is on. A program that edits the session file while the window is shut can have the switch on at
the next launch, and still needs one of those three. Each is a deliberate act by a program with this
user's full rights, and such a program can already press keys in this window through the compositor. An
agent that only reads the verb in the documentation and calls it is refused.

The two designs not taken. **The switch alone** is smaller, and any agent that learned the verb could
then prompt every other agent, past every line. **A question in this window for each send** would see a
real press, and would stop everything above but synthetic input. It costs the person a second press in a
second window every time, and one press is what the feature is for. It is the walk-back if that trade
stops looking worth it: queue the delivery as `request-tab` does and let the card's Enter admit it.

---

## The one to keep an eye on

**Site #8** writes `"{cmd}\n"` into a freshly spawned shell — the `claude --resume …` line that pane
was running. It goes into a new shell rather than a live conversation, which is why it is not
grouped with keepalive. Four things arrive here, and they are not equally human:

- **Session restore.** You reopened a saved session. Human-initiated in the ordinary sense.
- **Resurrect.** You picked a dead agent out of the 💀 menu. Same.
- **`ctl adopt --run`.** A line on a unix socket. `scripts/td-send` sends it from a Hyprland hotkey,
  which is a person — but the socket does not know that, and anything running as this user can send
  the same line, **including an agent**: `plugins/td-send/` exposes `pull_workspace` as an MCP tool
  and says so in its own description. This is the one place where something other than a person
  causes TD to compose a command and press Enter.
- **`TD_SEED_RESUME`.** An environment variable read once at launch, documented in `--help` as "type
  that into the first pane". `td-send` uses it when no TD window exists yet to receive the tile.

It is the closest neighbour to the concern in this codebase, and the honest description of the
guarantee is narrower than "a human did it": what actually holds is that `adopt` **cannot name an
existing pane**, so the blast radius of the socket is a new shell in a new tab. `tmux new-session -d
'cmd'` over its own socket is the same shape, and a reviewer may still ask.

If that trade stops looking worth it, the walk-back is to spawn the shell and leave the line
**typed but unsent**, so restoring a session ends with a human pressing Enter. That change is four
lines in `new_restored` and costs `td-send` its one-gesture migration.

---

## Checking the invariant

The audit is a grep, and it should stay one. Each line below states the count it expects, because a
check whose expectation is wrong on the day it ships is a check somebody switches off:

```
sed '/^#\[cfg(test)\]/q' app/src/pane.rs | rg -c 'self\.send\('  # expect: 4 — run_line, terminal_key twice (the erase and the key), cut_selection
sed '/^#\[cfg(test)\]/q' app/src/pane.rs | rg -c 'notifier\.notify\('  # expect: 12 — the eleven rows above but #5, which writes through send, with #2 and #4 twice each; code only, since the tests quote the call
rg -c 'keepalive' app/src/main.rs           # expect: 2  — the module doc, and the header-glyph count comment
rg -n 'Msg::Input|notifier\.0|notifier:' app/src   # expect: the type in vt/pump.rs and vt/socket.rs's test, the field in term.rs, and host.rs's own three writes (the recipe, write_to, a test) — nothing in pane.rs or main.rs
```

The fourth line is the one that is easy to forget. `Notifier` is TD's own type since the core swap
(`app/src/vt/pump.rs`), and its sender is private, so the old escape — `notifier.0.send(Msg::Input(…))`
on alacritty's newtype, whose sender was public — no longer compiles. What remains is
`Notifier::send(Msg::Input(…))`, which is public because the session host writes a pane's recipe and a
client's keystrokes through it. A call site written that way in the pane, or a `Notifier` cloned out
to another module, writes to a pty while passing every other grep on this page. The single primitive
is a convention this repository keeps, not something the type system enforces.

The second line is also a test: `the_manifest_counts_every_write_to_a_terminal`, in `pane.rs`, reads
this page, holds the count above to the code, and fails for a call site in a function the table does
not name.

A new `notifier.notify` call site is a change to this document, not just to the code. If you are
adding one, say in the pull request which row of the table it becomes and who initiates it.
