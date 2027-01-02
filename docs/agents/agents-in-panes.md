# Agents in panes

Terminal Delight hosts Claude Code and Codex agents and lets them see and reach each
other along lines a person draws on the Threshing Floor. This page is what an agent
working on that machinery, or using it, needs to know.

## Finding who did what

- **A build name in a transcript is not authorship.** Every MCP answer ends with the
  window's build name (`td-<sha>-<label>`), so any agent that called `list_panes`
  carries every build name. To find who built one: `git worktree list | grep <sha>`,
  grep Claude and Codex transcripts for that worktree path, then the worktree's
  reflog for the time. Codex rollouts are named by the day the session started and
  appended for days; read the last timestamp, not the file name.
- **A ledger timestamp moving is not a new identity.** The agent ledger
  (`~/.local/state/terminal-delight/agent-ledger/<pid>.json`) is rewritten on every
  `SessionStart`, so its `ts` moves long after the process started. To ask whether a
  session id changed, find the transcript the id names and read its birth time
  (`stat -c %W`); an id minted later names a file born later.
- **Which conversation a pane holds is decided in one place.** `app/src/paneident.rs` binds a
  whole window in one pass and labels each binding `Declared`, `Birth`, `Sole` or `Guess`;
  the bench, tool glyph, `pane_events`, the desktop recap and the agent wall take only the
  first three, so an unplaceable pane shows nothing rather than another pane's work.
  `terminal-delight bindings` prints the machine's answer, and
  `terminal-delight probe <shell-pid>` runs the resolver headless. The SessionStart ledger
  hook (`scripts/td-agent-ledger`, installed by `scripts/install-recovery-hook.sh`) is the
  exact rung. Never trust `CLAUDE_CODE_SESSION_ID` from a process environment: it is
  inherited, and every pane carries the same value. A Claude transcript is born at the
  first prompt, not at launch, and no live process holds it open.
- **`list_panes` is the window's belief.** It is served by the window from its stored pane
  mode (`Workspace::mcp_snapshot`), so a wrong-looking mode says nothing about who is
  wrong. Ask the kernel (`awk '{print $8}' /proc/<pane-shell-pid>/stat`, the foreground
  group) and the host (NDJSON on `/run/user/1000/terminal-delight/session-<key>.sock`:
  hello, then `list-panes`; `watch` streams mode pushes) separately. An agent holds its
  foreground group, so its classification never moves and a client bug repaired only by a
  mode push is permanent.
- **`leave_note` replaces a pane's sticky note.** It answers `posted: true` and says nothing
  of the note it replaced. Read the pane's `note` in `list_panes` first; if one is there and
  not yours, carry both in the new note or use `present_surface` on its bench, which
  replaces nothing. A replaced note can be recovered from the newest session backup under
  `~/.config/terminal-delight/sessions/backups/` that lacks yours.
- **A pane pid joins its Claude peer name in three hops.** pane pid → the agent socket
  `/run/user/1000/cc-socks/<agent_pid>.sock` whose parent is the pane shell →
  `~/.claude/sessions/<agent_pid>.json`, which carries `name` (what `SendMessage` takes) and
  the real `sessionId`. Peer names are not unique; when one resolves to two panes, fall back
  to `leave_note(pid)`. With MCP exposure off, run it backwards: find the sessions file by
  name, take its parent pid, and read `TD_SESSION` and `TD_PANE_ID` from that shell's
  environment.
- **Two agents under one shell split the key.** `paneident::resolve` answers which conversation
  a pane is in, keyed by the shell's pid; the agent ledger answers which conversation a process
  is in, keyed by the agent's own pid. They differ when one shell hosts two agents, so a store
  keyed per agent (the bench) uses the ledger's root, with `paneident` only as the fallback.
  `terminal-delight bindings` shows both.
- **TD's `grep` matches your own echoed query.** Searching for a string first types it into your
  own scrollback, as the tool call's echo, so a lone hit can be yourself; and a resumed session
  lives in a new pane, so the pid you remember can be stale. Before acting on a hit, rule
  yourself out (`whoami`, or `leave_note` and `declare_deliverable` called without a pid). A
  match whose text is only your query in a tool-result line is your own echo.

## Driving Claude Code and Codex

- **Claude's stream-json prints its tool list only after the first question.** With
  `--input-format stream-json`, the `system`/`init` message arrives after a user message; the
  `mcp_status` control request answers before. A `--fork-session` copy remembers the
  worker's tools and tries them, each refused with an error result, so a read-only
  guard (`app/src/askcopy.rs`) must kill on an ungranted tool whose result is not an
  error, never on the attempt.
- **A read-only Codex fork needs four switches.** `codex exec fork <thread> -c sandbox_mode=read-only -c approval_policy=never --ephemeral`
  blocks writes, but the user's MCP servers stay loaded (`--ignore-user-config`), the
  built-in apps connector still answers (`--disable apps`), and web search still runs
  unless `-c web_search=disabled` (`tools.web_search=false` is the wrong key). For Claude,
  `--tools "Read" --strict-mcp-config` on a `--fork-session` removes tools outright. Check
  the tool list a sandboxed agent reports, never the flags you passed, and re-probe on
  every version bump. The measurements are in
  `docs/plans/pane-agent-access/evidence/2026-10-22-fork-probes.md`.

## Artifacts and handovers

- **A printed deliverable reaches the artifact chip by two roads.** The screen scan
  reads a `Deliverable:` line, and `app/src/derive.rs` turns each agent's newest
  transcript line into an artifact card; the handover ledger dedupes them, so on disk
  a lost race looks exactly like a miss. Measure a path's miss rate against what the
  person sees and what the record keeps, separately: `scripts/handover-misses.py`
  does both.
- **The binary ships the briefing kit.** `app/src/briefkit.rs` embeds `app/skills/` (the
  `briefing` skill whole, plus only the build parts of `decision-brief` and
  `fancy-pants-brief`) and writes it to `$XDG_DATA_HOME/terminal-delight/skills/`; the
  launch paragraph is `surface.rs` `brief_paragraph`. The kit is vendored from one
  agent-skills commit named in `app/skills/SOURCE`. When briefing changes upstream, run
  `scripts/sync-brief-skill`, then `cargo test briefkit` and `cargo test surface` (cargo
  takes one filter per run), and read the skill's diff
  for anything `brief_paragraph` should follow. The notes-format fixtures are synced by
  `scripts/sync-brief-fixtures`.

## Surfaces on the workbench

- **A surface that round-trips through disk needs three invariants.** The file's
  name and the document's id are the same thing (`drop_surface` in
  `app/src/surfacefeed.rs` fills a missing id rather than letting `surface::parse`
  invent an `anon-` one); a retire removes the file, or the surface comes back on the
  next restart; and a second arrival may only make an origin more specific, because
  the watcher re-reads the file the verb just wrote as `Origin::FileDrop`, which
  cannot name a writer. The third one ships green if you forget it.

## The Threshing Floor

- **Agent access is an org chart.** The Threshing Floor (first called the War Room)
  opens from the agent counter at the top right. Lines run between seats at rungs
  (see, read, ask, prompt); no prompt travels without a line. An ask runs in a forked
  read-only copy of the worker, so the worker never sees it; every copy waits for a
  person's yes by default. Lines hang on seat ids saved with each pane, because pane
  ids restart with the host. The design record is `docs/plans/pane-agent-access/`.
- **Name a pane the way the left bar does.** Every Floor and rail site names a pane
  `PROJECT › group › tab · header title` through `threshing_floor::PaneName`,
  `Workspace::spine_path` and `TerminalView::header_title`. Find a pane's tab with
  `tab_with_leaf`; `tab_index_of` matches a tab's first pane only.
- **A guessed conversation shows "unknown", never a stranger's words.** A pane bound by
  `vitals::Bond::Guess` (a `codex resume --last` pane, until a rollout proves it) can
  carry another conversation's bench. `pane::bench::speaks_for_itself(bound, bond)`
  (exposed as `TerminalView::bench_is_its_own()`) hides it, so the Floor card says
  "conversation unknown" and `ask_agent`'s cheap answer drops the summary. Copies refuse
  anything short of `Bond::Declared`.
- **Floor gestures follow the hierarchy.** Parker's rules (2026-10-29): drag the child onto
  the parent (the card dropped onto is the actor; an Alt-tether drag is the explicit
  exception); the search filters the pool only, never cards already on the chart, and the
  pool's count is its own; a pane's header shows model and effort ("OPUS 5.5 MAX"), never
  the harness, and `shell` for a raw shell, with an unnamed pane's default title its pane
  number; a sleeping agent is not a shell, can be seated, and seating it does not wake it.
  Check a new floor gesture or view against these before building.
- **Prompting an agent reads rest off the screen and the reply off the transcript.** The prompt
  rung (`app/src/prompt.rs`) types another agent's words into a worker's conversation. The
  screen comes to rest about half a second before the transcript holds the reply, so the
  read retries; a short turn can slip between looks, so the pane's own scan stamps when a
  turn began. Claude stores a long paste as `<pasted_content …>` and Codex draws
  `[Pasted Content N chars]`; the prompt's own number (`Threshing Floor prompt <id>,`)
  survives in both transcripts and is what proves which conversation answered. A prompted
  sleeping worker is woken from its saved conversation and told so (`prompt::WOKEN_NOTE`).
  Parker's answers: slower is better (settle 5 s, Enter 1 s after the paste), and prompting
  never travels without a person-drawn prompt line.
- **The War Room is the Threshing Floor, except where it is kept on purpose.** Parker renamed
  it everywhere on 2026-10-27 ("we want this to be non-combative"). Use "Threshing Floor" in
  new code, docs and talk. Kept on purpose, never to be "finished": the saved keys
  `war_orgs`/`war_org` (serde renames in `main.rs`), the ask record's legacy directory
  (`LEGACY_DIR` in `app/src/askrecord.rs`, read beside the new one), and dated reports,
  handoffs, plan evidence and the `docs/plans/war-room-*` folder names. Older records say War
  Room. A floor card's feedback pill counts saved notes or concurs only: a read or an open is
  not interaction.
- **A pinned note does not start a turn.** `leave_note` draws on the pane's glass; nothing types
  it into the agent's prompt, so an order left that way waits until the agent happens to look.
  An order that cannot wait for the worker's turn to end goes as `prompt_agent` with
  `steer: true`: it is typed into the running turn and the worker takes it at its next tool
  call. It is taken beside your own open prompt to that pane, so `prompt_busy` does not stop it
  (#1515).
- **A window swap loses calls in flight.** When the window is swapped mid-session, a verb in
  flight (a `start_team`, say) may or may not have happened. Check before sending it again:
  nothing deduplicates a repeat, so a second `start_team` starts a second team. For a team,
  `list_panes` shows whether its panes appeared. `prompt_status` for
  prompts sent before the swap reads `expired`. Seats, roles and lines survive. Confirm a
  prompt's delivery by grepping the worker's transcript for `Threshing Floor prompt <id>` and
  read its reply there or with `ask_agent`.
- **A team member can start as a fork of a conversation already paid for.** `start_team`'s
  per-agent `fork` takes a Claude conversation id (a Claude pane's `agent` in `list_panes`)
  and starts the member with `--resume <id> --fork-session`. On 2026-12-21 an interactive fork
  read 66,255 tokens from cache and wrote 1,338, where a cold start wrote 8,469
  (`docs/plans/start-team-fork/plan.md`). Claude finds the conversation by id in any project
  folder, so the parent may have been had elsewhere; the saving needs the same model and a cache
  still warm. A different appended briefing costs only its own tokens.

## Hooks and transcripts

- **A hook cannot tell a wake-up from typing.** Claude Code fires `UserPromptSubmit`
  for turns nobody typed (task notifications, cross-session messages, scheduled
  wakes); more than half of what the mailboxes once called "prompt" was machine
  talk, drawn under the word YOU. Classify the text before it becomes a fact about a
  person: the whole message must be one kebab-tagged element
  (`<task-notification>`, `<cross-session-message>`, `<system-reminder>`,
  `<local-command-stdout>`), opening and closing with that tag, because a person
  quoting a notification is still the person talking. Transcripts have the same
  property; `typed()` and `codex_typed()` in `app/src/transcript.rs` are the reader's
  classifiers, a second guess beside the hook's. If they ever disagree on a record,
  suspect the pair.
- **A hook can fire for a tool call the transcript never records.** Claude Code once
  fired `PreToolUse` for an AskUserQuestion four seconds after `Stop`, with no
  transcript record and no `PostToolUse`, and the round it opened pinned a working
  pane's blinker. When a tab blinks on a busy agent, check that pane's `inbound.jsonl`
  for a `question` after a `reply` before suspecting the screen reader.
- **A pending question is invisible on disk.** Claude Code writes an AskUserQuestion to the
  session transcript only when it is answered (the call and its result land as adjacent
  lines), so while a person decides, the transcript has nothing. A `PreToolUse` hook
  matching AskUserQuestion fires before the picker paints and carries the whole
  `tool_input`; the pre-phase payload has `questions` and no `answers`. That hook, not the
  transcript, is the source for a whole round (`app/src/channel.rs`).
- **A refused tool fires no `PostToolUse`.** When a person rejects a tool call, the tool never
  runs, so a hook adapter records nothing after `PreToolUse`, and a UI holding "waiting on
  you" on a hook record waits forever. The transcript is the only witness: a `tool_result`
  with `"is_error": true`. Key on `is_error`, never on the English sentence.
- **A PreToolUse hook can pre-answer `AskUserQuestion`.** Returning `updatedInput` with an
  `answers` map (question → label; several labels joined by `", "` for multi-select) answers it
  before the picker paints; this is the keystone of the agent channel
  (`docs/spec/td-agent-channel.md`). Never test it headless: `claude -p` has no question tool
  at all. Drive an interactive session under a pty, in a trusted folder, with `CLAUDECODE`
  and `CLAUDE_CODE_*` unset in the child. A waiting hook bounds itself under the 600-second
  command-hook timeout (`TD_ASK_WAIT_S`).
- **Buffer a once-only feed until its key arrives.** A pane's first prompt lands about a second
  before `paneident` can bind it to a conversation, and the channel journal is read by byte
  offset, once. Filing only when the key exists lost the start of every conversation; the pane
  holds unfiled records (`wb_unfiled`, capped) and writes them shifted on the binding edge
  (`Rec::shifted`). Test the relative structure after the shift, not absolute numbering.
- **A replayed feed needs idempotent consumers.** A fresh window re-reads `inbound.jsonl` and the
  mailbox from the start, because the offsets live in memory: that is how it rebuilds a pane's
  channel state (`replaying_the_journal_leaves_the_state_where_it_was`). Any consumer that
  writes to disk needs an identity computed from the record's own stable fields (prompt id,
  tool-use id, segment, surface id plus a digest), never a clock or a counter: the transcript
  writer refuses a name already in its file (`Rec::identity`). Before adding a writer
  downstream of the sweep, ask what a restart replays into it.
- **Arrive on the first sample, leave on a settled one.** A question read off the screen appears
  on the first parse that shows it and is retired only after `SETTLE_SWEEPS` consecutive sweeps
  without it, because a redraw (fullscreening the window) is a blink. Companion rules in the
  screen reader: a failed parse is not an answered question; never key on a colour; cut a
  second column at box-drawing characters before reading options; detect "working" by shape
  (elapsed time plus tokens in a bracket), not by the verb list.
- **Read the agent's binary before guessing its screen.** Everything the bench knows about an
  agent it reads off that agent's screen, and every guess about the wording was wrong at least
  once. Before writing or trusting a reader in `screenread.rs`, grep the agent's own bundle for
  the literal, transcribe real rows into the test (the module's rule:
  `every_public_reader_has_a_test_in_this_module`), and re-grep when the agent's version bumps.
- **Give the quiet state a positive test.** The status classifier (`app/src/hud.rs`) once had
  positive tests only for working, errored and blocked, so every resting agent read as unknown
  and the rail's unreadable lane filled with idle panes. `is_resting` gives rest evidence of its
  own (the idle furniture an agent prints at its prompt), and it is consulted last, after
  working, error and blocked: a wrong needle can only turn an unknown into a rest, never hide a
  live turn or a question. That ordering has its own test; never add a rest needle
  speculatively.
- **A status line counts for where it is drawn, not for the words in it.** Agents here write about
  rate limits, permission prompts and spinners all day, and each of those words in a reply once
  read as the agent's own state. With the agent's input box on screen, a question counts only
  below it, a running turn only on the row just above it or in the footer, and an error only
  where the program prints one; a screen that can't settle it is unknown. `app/src/statusfuzz.rs`
  makes screens whose true state is known, with prose that quotes the same furniture above them.
  Add a new screen's furniture there as well as in a named test.
- **An agent's footer truncates, so a needle can vanish.** Claude Code's status footer is
  responsive: in a narrow tiled pane the phrase a detector greps for is never printed, not
  wrapped. `agent_is_thinking` anchors on the spinner line, which is short and survives any
  width. When reading another program's UI, anchor on the shortest thing it always prints, and
  verify at Parker's tiled width (TD's MCP `grep` shows wide and narrow panes side by side).
- **A `<synthetic>` turn is not a measurement.** Claude Code writes assistant records with model
  `<synthetic>` and an all-zero usage block for interrupts, API failures and session bridging,
  sometimes as the last record. Reading "the current context" from `turns.last()` then reports
  zero. Filter on the measurement (`input + cache_creation + cache_read > 0`), not only on the
  model string, and give such a record no share of the session's time span either.
- **A transcript carries far more than TD reads.** Claude's session JSONL holds `thinking`
  blocks, `is_error` on every tool result, `isSidechain` for subagent turns, `message.usage`
  per turn, a timestamp on every line, the MCP server a tool came from
  (`attributionMcpServer`) and the auto title (`ai-title`). `app/src/mcp_tail.rs` keeps only
  each tool call's time, name and a summary capped at 120 characters, which is right for its
  job; widen it rather than treating it as the ceiling when a feature needs more.

## Typing into an agent

- **A menu is a stop condition, not a clock.** Keystrokes held while a modal picker is
  up are released when the picker clears, never on a timeout: typing a sentence into a
  menu chooses options, and one may be a permission gate's Yes. The screen read needs
  three answers (our menu, somebody else's, none), and "a menu is up" is read from two
  signals, the footer and the gutter mark a live picker draws on its selected row
  (`app/src/screenread.rs`): some pickers, Claude's effort picker among them, have no
  footer at all.
- **An agent outside a TD pane cannot hand TD a document.** `declare_deliverable` and
  `open_document` resolve "your own pane" from the caller; a session with no
  `TD_PANE_ID` (one run from T3 Code, say) reaches the MCP server but both refuse it.
  Hand the brief back as a `file://` link and say the hand-off was refused; never pass
  another pane's pid.
- **A slash command is not the change.** Claude Code answers `/model` and `/effort` with a
  modal picker, so typing the command changes nothing and anything written after it lands
  in the menu (digits pick options). Anything that types a slash command on somebody's
  behalf watches the screen and answers the picker (`screenread::harness_confirm`,
  `workbench::dial_step`), and also has a path for when no picker comes (a cheap level, or
  Codex, applies outright). Check a new Claude version's picker strings with `strings` on
  the binary rather than guessing.
- **A stop must leave what the start needs.** `host::next_mode` holds a pane at Claude or Codex
  while the alternate screen is up, and a process killed by a signal never lowers it, so a
  `SIGKILL` stop would have withheld LAUNCH for ever. END sends Ctrl+C twice through
  `bench_deliver`, which lets the agent exit cleanly. Design a stop and its sibling start
  together, and ask what a kill destroys that recovery reads.
- **Launching an agent never flips the face.** `launch_agent` contains no `set_face`, guarded by
  a source scan: it flipped a person off the bench they had just pressed a button on. A new
  pane chord also goes on `keystroke_bytes`' exclusion list, or it reaches the shell as
  `ESC <char>` too.

## The surface protocol

- **A retired wire key lives on in the texts agents read.** Removing a surface-protocol key
  from the Rust leaves it in `surface::launch_briefing()`, the `present_surface`
  description in `app/src/mcp.rs`, `docs/spec/td-surface-protocol.md`,
  `docs/spec/agents-md-snippet.md` and the machine-global agent rules outside the repo.
  Gate on what the briefing function returns (survivor named, dead spelling absent), and
  prove the gate with a mutation. Consume the legacy key into its successor rather than
  refusing it (`new.or(legacy)` after the parse), because a briefing stays in a running
  agent's context until it is relaunched; widening acceptance does not bump the version.
- **A tool call that holds must finish inside the relay's ten seconds.** `terminal-delight mcp`
  waits at most 10 s for one answer (`app/src/ctl.rs`), then exits 2, and the agent's MCP
  client marks the server failed for the rest of its session. A long-poll verb must finish
  well inside that, counting window round trips (each can wait `SNAPSHOT_BUDGET`, 5 s, on a
  busy window); `prompt_status` caps at 6 s. Raising the relay's budget does not help agents
  already running.
- **Any window's MCP tools can be called from a shell.**
  `TD_SESSION=<key> terminal-delight ctl mcp from <key> - rpc '<json-rpc line>'` calls any
  tool the window serves (`-` means the pane is unknown). The session's `[mcp] enabled`
  must be true. Read `result.content[0].text` or `result.structuredContent` on the last
  JSON line. This is how to prove an MCP verb end to end on a rig with no MCP client.
- **Repurposing a key refuses its old senders.** Giving an existing wire key a new meaning
  (TDSP's `brief` had been an alias for the required `layman`) turns a valid payload into a
  refused one. Collect every candidate into its own `Option` during the walk and resolve in
  one ladder after the loop: the required field takes the first that exists, the
  repurposed key as its last rung; the new optional field takes what is left, filtered by
  `!= required`. Test the whole cross-product in one table.
- **Every `.json` in a pane's mailbox is a surface unless the sweep names it.**
  `surfacefeed::sweep_pane` parses every `*.json` in `surfaces/<session>/<pane>/` as a
  surface, and a failed parse becomes an `unclassified` card. A file the window writes there
  (the `bench.json` beacon) must be in the sweep's skip list with a test; prefer a
  subdirectory or a non-`.json` extension for window-owned state (the `.jsonl` channels
  survive only by their extension).

## Sleep and wake

- **A wake line must not name a folder that dies with the agent.** The skill bridge execs
  Claude with `--add-dir`/`--settings` pointing into a per-pid skill-receipts run folder that
  the next launch prunes, so a wake script copied from `/proc/<pid>/cmdline` fails with
  "Settings file not found". `skills::wake_launch_line` strips the pair and wakes through the
  bridge shim. To check a wake without touching the conversation, resume with
  `--fork-session --model haiku -p` and `TD_SKILLS_SESSION=probe`, then delete the fork's
  transcript.

## Questions and the bench

- **The ask deadline is a budget from the ask.** `scripts/td-agent-hooks` holds an
  `AskUserQuestion` for `TD_ASK_WAIT_S` seconds (default 540, under the harness's own
  600-second hook timeout), measured from when the question was asked. It covers reading,
  answering every question and pressing submit, not a grace period after the last
  answer. A round that waits for a press is a data-loss surface; treat it so.
- **A round of questions is one thing to a person.** An `AskUserQuestion` round of three is
  three surfaces and one decision. A round has no id on the wire, but every card carries the
  same ordered step list, so `workbench::in_same_round` compares that. Before writing a
  predicate over `SurfaceId`, ask whether the person would call two of them one thing; if
  so, compare what is stamped identically across the group. The reproduction is a gesture:
  answer question one, then click its tab to look back at it.
- **The bench composer is a document, not a mirror.** Nothing typed in it reaches the agent
  until SEND, and then it goes as one message through the channel
  (`docs/spec/td-agent-channel.md`). Ctrl+C copies and Ctrl+X cuts; the interrupt is a key you
  aim (Ctrl+G, or the strip's PAUSE TURN). An earlier composer mirrored the agent's own
  readline, so every key kept its terminal meaning and Ctrl+C in a text box ended a session.
  `bench_key` now edits the local draft and `bench_send` sends it. Before designing a rule
  about what a surface may send, grep for where the bytes leave (`self.send(`).
- **The copy may already have decided it.** Before asking Parker how a surface should behave,
  grep its own labels, empty states and tooltips: a shipped user-facing string is a
  commitment, and code that contradicts it is a bug. Implement what the string says and name
  the string you followed.
- **Gate an offer on the process, not the record.** LAUNCH AGENT was once gated on
  `bench.is_empty()`, and an agent's surfaces outlive it, so the one pane that had run an agent
  could never start another. Read a gating predicate aloud: if it offers to start or stop
  something and its noun is not that thing, it is the wrong condition. When a transition funnel
  handles one edge (an agent arriving), ask what the other edge (it leaving) should do.

## MCP and the shell door

- **The MCP relay dies with its window.** `terminal-delight mcp` is a stdio relay the agent
  spawns as a child; it resolves one window, and when that window is replaced an agent's
  terminal-delight tools can vanish for the rest of its session while `claude mcp list`
  still says connected, or the relay can re-attach to another window that calls itself the
  same session. Check every answer's `instance` footer (window and build) against the window
  you expect. The tools stay reachable through the shell door as your own pane:
  `terminal-delight ctl mcp from <session> <pane> rpc '<tools/call json>'`. A relay runs the
  binary it exec'd, so a fix reaches only relays started after it; restarting windows does
  not respawn them.
- **The Threshing Floor is a reading boundary with a fence round the person's verbs.** The org
  chart (`threshing_floor::reach`) gates what an agent may read. Two other doors were found
  open in the 2026-10-23 review and fenced: the control socket's person-acting verbs
  (`bench`, `doc`, `adopt`, `tabs`) are refused unless the window was launched with
  `TD_MCP_SCRIPTED=1` (a property of the window, so no caller pid is trusted; an earlier
  pid-ancestry fence failed open), and every MCP write verb goes through one shared write
  gate whose reach is rechecked at effect time against the sender's current seat. Parker's
  bar: "the fence is not just useful UX, it is a secure boundary (mostly) … AS LOCKED UP AS
  WE CAN REASONABLY MAKE IT", with every guard tested. Everything runs as one unix user, so
  this is not isolation from a determined agent with a shell. The deferred slices (a bwrap
  jail round the read-only copy; per-pane tags and string sanitising) are designed in
  `docs/plans/war-room-fence/00-status.md`.
- **An agent reaches the window through the control socket.** `terminal-delight mcp` is a relay
  that finds its window by walking `/proc` parents for its control socket (pass `--pid` where
  that walk fails, under tmux for example). Nothing answers until the window's policy allows it:
  `ctl mcp on`, then `mcp writes on`; `mcp expose all` also exposes plain shell panes' cwd and
  scrollback, so add it only when needed. `mcp status` reads it back. The config API speaks the
  gauge's track percent, not the factor on screen (see "A slider percent is not a factor").
