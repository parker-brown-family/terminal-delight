# Runtime internals: host, panes, keys and resources

How the running program is put together, written for an agent about to change it.
The window and the session host are separate processes; panes, rest and sleep,
keys and the workbench each have rules that no compiler checks.

## Keys

- **Assert keystroke tables disjoint.** Two tables claiming one chord compiles and
  passes every test, and surfaces weeks later as "the split key broke". `alt+v` splits
  the focused pane and `alt+b` is readline's word-back passed through the bench
  composer. When adding a chord, test it against every other table, iterating the
  source list (`Shelf::ALL`) rather than the keys. Where a bare key already means
  something in a lower table, consult the new chord above it.
- **Alt+1–9 are pane marks, not tab positions.** A tap on key-up goes to the marked pane
  and a 300 ms hold marks the focused one (`keylayer::TabChord::Mark`,
  `app/src/navkeys.rs`). Alt+O, Q, E, 0 and `)` are window chords (`keylayer::nav_chord`),
  Alt+[ is scroll mode, and Alt+B is deliberately free because it is readline's
  back-one-word. Alt+O is a ladder about the focused pane only (`navkeys::artifact_step`):
  its newest artifact or ask, then its own numbered artifacts, then every pane's;
  never decide a rung from what other panes have open.
- **A new chord needs every language.** Add strings to all nine languages (the `Strings`
  table in `app/src/lang.rs` and `Chrome` in `app/src/lang/chrome.rs`), with no
  fallback, and check the `pin_is_taken` tests.
- **Every write to a terminal is in the manifest.** Each `notifier.notify(` call in
  `app/src/pane.rs` must have a row in `docs/security/terminal-input.md`;
  `the_manifest_counts_every_write_to_a_terminal` fails on the count until the row and
  its `# expect:` count are added.
- **A chord that dies everywhere with no TD change is a compositor bind.** Hyprland takes
  a chord before any window sees it, and `hyprctl binds -j` lists keycode binds with an
  empty key, so a name filter shows nothing. Grep `~/.config/hypr/*.lua` first. Another
  tool's installer (Reel's) re-appends its bindings at the end of `bindings.lua` on
  every update; TD's overrides live in `~/.config/hypr/td-keys-keep.lua`, required
  after the bindings.
- **A click belongs to a program that asked for the mouse, except in an agent's pane.**
  Claude Code and Codex ask for it at times, and what a person does there is select what
  the agent wrote. Shift held keeps a click for the window everywhere
  (`app/src/pane/mouse.rs`, #1676).
- **A new keyboard surface must join `overlay_owns_keyboard`.** A surface that takes the
  keyboard by focusing the workspace (the composer, the relate dialog, the right-bar
  flyout) must be counted in `Workspace::overlay_owns_keyboard` in `app/src/main.rs`, or
  the render's focus plan defers `focus_active` and hands the keyboard back to a pane one
  frame later. Pair the flag with a render check that drops it when a pane is clicked,
  and test with a window test that draws twice after taking focus.
- **Every TD text field takes all three paste chords.** Omarchy's Super+V sends Ctrl+V to a
  window it does not tag as a terminal and Shift+Insert to one it does (Super+C likewise
  Ctrl+C or Ctrl+Insert), and its clipboard manager always types Shift+Insert. TD now tags
  its own windows as terminals (`app/src/desktop_glass.rs`). Any surface that edits text
  claims Ctrl+V, Ctrl+Shift+V and Shift+Insert together, before the pane's chords; test the
  family, not one chord. Build for Omarchy first.
- **Taking over a chord retires its installer.** When a chord, port, path or marker block
  changes owner, `git grep` every installer that writes it, in all its spellings
  (`SUPER+ALT+T`, `SUPER ALT, T`), and retire them in the same change: Hyprland raises no
  conflict for two binds on one chord, so both fire. SUPER+ALT+T belongs to the key sheet
  (`scripts/install-keys-hotkey.sh` strips the old td-send block). SUPER+ALT+P calls
  `terminal-delight ctl paint toggle` directly; the old Omarchy palette plugin is gone, and
  settling paint across a workspace's windows is TD's job (`ctl::fold_paint_on_my_workspace`).
- **A keybinding is verified only by pressing it.** A chord can compile, render a help row and
  pass every test while nothing dispatches it: a binding in `Workspace::on_key` never fires while
  a terminal has focus, and an input method takes a chord before the compositor sees it (fcitx5's
  Unicode addon owns Ctrl+Shift+U, so never hand that chord out). When a chord does not fire,
  log the keystroke the handler receives before reading code, then eliminate outward: the app,
  `hyprctl binds`, the input method.
- **A producer gated on one view cannot feed another.** Before wiring a consumer to an existing
  sweep or poller, read the conditions it runs under: the vitals sweep runs only while the
  overview wall is open, so a value pushed from it never reached the bench, which is drawn
  exactly when the wall is not. Pick a producer that runs whenever the consumer is shown (the
  always-on tool sweep), or call the path unverified until it is seen on screen.

## Rest, sleep and memory

- **Moving a process into a cgroup does not move its memory.** The window moves each
  hosted pane into its own `td-pane-…` systemd scope after the host starts it; cgroup
  v2 leaves pages charged where they were first faulted, so the scope's
  `memory.current` undercounts and `memory.reclaim` cannot reach them. Measure a pane
  as the sum of `Pss` + `SwapPss` from `/proc/<pid>/smaps_rollup`, and make processes
  start inside the group (a wake script waits until `/proc/self/cgroup` names the scope
  before `exec`).
- **A frozen or missing agent is usually resting, not hung.** An agent pane untouched
  for 10 minutes is frozen (`cgroup.freeze = 1` on its `td-pane-<session>-<pane>-<shellpid>.scope`
  under `app.slice`); after an hour of rest by default (`agentcfg::SLEEP_AFTER_REST_MIN`,
  overridable as `sleep_after_rest_min`) a Claude agent is ended with SIGTERM and its
  conversation kept. A key in the pane wakes it into a new pane id. The rest record is
  `~/.local/state/terminal-delight/rest-<session>.toml` and the relaunch script sits in
  that state folder under `wake/`. Before calling a pane hung, read its scope's
  `cgroup.events` (`frozen 1`) and the rest record; never thaw or kill a `td-pane-*`
  scope you did not create. `TD_AGENT_REST=0` in the window's environment turns the
  feature off. Sleep is refused until Claude has saved a non-empty transcript
  (`agentrest_io::conversation_saved`), because Claude writes it only after the first
  prompt.
- **Claude's own status word says idle while a wakeup is pending.** Claude Code's
  `~/.claude/sessions/<pid>.json` reads busy or shell while a background subagent or shell
  works, but idle while a `/loop` `ScheduleWakeup` waits, so rest would freeze a self-paced
  loop. `app/src/agentrest.rs` reads the transcript for a pending wakeup for that reason.
  Before calling a long-running agent safe from rest, ask which mechanism carries the
  waiting.
- **Find a file reader without strace.** `ptrace_scope` 1 blocks strace and gdb here, and
  `perf trace` needs tracefs. When a thread burns CPU that perf barely samples, read
  `/proc/<pid>/task/<tid>/io` `rchar` per thread over a few seconds, then poll
  `/proc/<pid>/fd/*` in a tight loop to name the file it keeps open. A reaped child's I/O
  folds into its parent's `/proc/$$/io`, so `rchar` around a `terminal-delight bindings`
  run measures one binding pass per build.

## The terminal core

- **Anything on the per-byte path is timed before it merges.** Three guards in front of
  rio-vt's parser once took coloured text from 138 to 88 MiB/s unseen, below the figure
  the core was chosen on, with every behaviour test green. Time a hot-path change
  against that figure with `what_the_guards_cost` (an ignored test in
  `app/src/vt/rio.rs`; `TD_BOUNDARY_STREAM=<file>` feeds it a recorded stream, and the
  bake-off corpus is in `~/.cache/td-core-research/perf`). Scan with `memchr` and
  `memmem`, never `iter().position`, and carry a partial pattern across a chunk
  boundary.
- **`mpv --vo=kitty` is the real-software test for Kitty graphics.**
  `mpv --vo=kitty --vo-kitty-use-shm=no --no-audio --really-quiet --loop-file=inf <video>`
  plays video in a pane (`assets/start-crawl.webm` is a candidate). Third-party software
  drawing pictures beats a hand-written script as evidence. To see what a program writes,
  run it under Python's `pty.fork()` with `TIOCSWINSZ` set including pixels and regex the
  `\e_G` commands.
- **rio-vt is the core, and the question is settled.** TD owns the read loop, PTY and lock in
  `app/src/vt/`; rio-vt is the only core TD ships, and `core-alacritty` is a test-only
  reference that Terminal Lab and CI compare against (issue 826 tracks removing it). Any
  change to a terminal's reading goes through `crate::vt` and is tested on both
  (`cargo test`, `cargo test --features core-alacritty`). The numbering in
  `app/src/vt/types.rs` is frozen: it is the host protocol's wire format, hashed by the
  divergence guard. A core bump is a window/host compatibility question: the protocol can
  stay version 1 while two cores parse differently, which is why `app/src/vt/hold.rs` holds
  synchronized-update bytes itself by rio-vt 0.5.28's rules (150 ms, 2 MiB).

## Host and window

- **A hosted pane is read twice.** The host tees each chunk to the window and then parses
  it, so the host's core and the window's replica both read the stream. Anything the
  first reader consumes (a Kitty temporary file it must delete, shared memory) is gone
  for the second. For any feature with a side effect on read, ask what the second
  reader sees, check it in a hidden window on a real host, and fix it in the host's tap
  (`app/src/picturewire.rs`), which runs before the host's own core parses the chunk.
- **Clipboard access belongs to the window.** The window has `DISPLAY` and
  `WAYLAND_DISPLAY`; a long-running session host, and the agents under it, may have neither,
  so forwarding Ctrl+V makes an agent fetch an unreachable clipboard. Read the image in
  the window, save it through the per-pane paste store, sanitize its bracketed path with
  `paste_bytes`, and deliver workbench pastes with `bench_keystroke` so the modal guards
  stay in force.
- **Pin git's diff format when parsing it.** A person's git config reaches every `git` TD runs
  as them: Parker's prints `c/` and `w/` prefixes (`diff.mnemonicPrefix`). Code that parses
  `git diff` or `git show` passes `--src-prefix=a/ --dst-prefix=b/ --no-color --no-ext-diff`
  (the flyout does, `app/src/flyout_view.rs`), and tests against a real repository in the
  fixture (`testsync::forks_and_locks`), not only a literal string.
- **Read a subprocess while it runs.** A runner that waits for exit and then reads a piped
  stdout deadlocks once the child fills the 64 KiB pipe, and presents as a timeout
  (`engstate`'s git runner drains on a thread for this). A shell pipe such as
  `cargo test | tail -5` is not this shape: `tail` drains as it goes. A fixture must out-talk the pipe: untracked files
  in a subdirectory collapse to one porcelain line, so put them at the root.
- **TD owns its own Hyprland border.** Under an unboxed skin (TERMINIMALIST), a one-second
  watcher in `app/src/desktop_glass.rs` sets `border_size` to 0 on this process's own
  windows, and sends `unset` on leaving the skin so the desktop's border returns. A TD window
  with no border: check the skin before the Hyprland config. The prop is `border_size`
  (`no_border` is a window-rule field, not a valid `set_prop` name).

## Documents and reading

- **A person's open is read; an agent's open is small.** A page or Markdown file a person
  opens (Alt+click, "open here", bench links, the artifact chip and rail, links in the
  reader) goes through `TerminalView::open_to_read` (`app/src/pane/doc.rs`) and opens in
  the FOCUS reader's frame, taking the keyboard (`keylayer::Layer::Reading`); a saved
  GAUGES › FLOATING DOCUMENT toggle can choose the glow pane instead. An agent's
  `open_document` goes through `open_here` → `open_float`: a small square, read in the glow
  pane for pages but without moving focus. Pictures, PDFs and clips are never read. A new
  open path for a person calls `open_to_read`, never `open_float`; `ctl doc here` calls
  `open_float` directly.
- **While reading, the reader owns the keys.** A key the window acts on after bubbling must
  be claimed on the window rung while reading, or `Layer::Reading` eats it
  (`tab_page_chord`); a pane chord that writes to the PTY stands down while reading
  (`keeps_paste`). Sending notes (Ctrl+Shift+Enter or ↪) closes the document once the
  agent reports it done.
- **The FOCUS frame paints over every window overlay added before it.** Anything meant to
  show while reading (the artifact rail) is added after `.children(focus_overlay)`; a test
  pins the rail. The frame closes when focus lands on another pane, but only after its own
  pane held focus once; a test that needs another pane's document open while focus is
  elsewhere uses the agent's square (`open_float`).
- **Never put machine names on a person's surface.** The note box shows no `#id`.
- **Headless Chromium does work no page asked for.** A Chromium upgrade can add per-context
  browser UI silently: Chromium 152 started an omnibox WebUI renderer for every new
  browser context. `app/src/docview/snapshot.rs` disables those features; Chromium honours
  only the last `--enable-features`/`--disable-features`, so merge them. When HTML opens
  regress after a Chromium update, trace one open and list renderer URLs per pid before
  touching code; wall time under load is noise. The plan is
  `docs/plans/html-open-latency/`.
- **A brief is photographed without its panels' backdrop blur.** `BRIEF_UNBLURRED` in
  `app/src/docview/snapshot.rs` applies where the kit's `--glass-blur` is set; dialogs, `.tip`
  cards and other pages keep theirs. A brief that looks crisper here than in a browser is this
  rule. Judge such a change inside Terminal Delight and by processor time as well as first
  paint: the browser alone promised half the wait, and the app gave 60 ms.
- **Video and sound play through libmpv, loaded at first use.** `app/src/docview/mpv.rs` opens
  libmpv with `dlopen` the first time a video opens (no crate, no link): a control thread owns
  the handle and a render thread the software render context. A video in the floating square
  is a clip, played once in its own box above the square; on a Document face it loops. A sound
  draws its waveform (`mpv::Picture::Waves`) in the pane's accent. Without libmpv the refusal
  is `engine_refused` in `app/src/pane/doc.rs`; tests answer "is there a libmpv" with
  `set_video_ready`, not the machine's library. Prove a change with `scripts/video-check.sh`
  in a hidden window, with sound routed nowhere and `TD_MPV_AO=null` (merely pointing the
  sound servers at nothing hangs mpv's output probe after a few clips).
- **The document square draws its own notes layer.** A brief in TD's floating document square is
  one headless-Chromium snapshot (`app/src/docview/snapshot.rs`) with the brief's own notes
  chrome hidden, and TD draws its own layer over it (`app/src/docview/notes_ui.rs`, the stamp from
  `app/assets/img/concur-stamp.svg`); no CSS animation plays there. Before changing a brief's CSS
  or notes script for a look complaint seen in TD, compare the page in a browser: if it matches,
  the fix belongs in the docview layer. `app/src/docview/extract.js` reports elements inside
  closed `<details>` as zero-sized, or they stack invisible note buttons over the visible ones.

## The session host

- **No answer from a session host is not "no host".** Before a window brings a session
  back from its file it asks two things: does anything listen on the socket, and is
  `sessions/<key>.host.lock` held (`hostctl::reach`). If either says yes, every agent in
  that file is still running and restoring starts each one twice. Found by pausing a
  host with SIGSTOP and opening a second window: four stand-in agents became eight.
- **Never make a feature depend on a new field from the session host.** The host owns the
  PTYs, so a field it must send works only after someone ends every pane in the session;
  until then it fails against every running host. Ask the kernel instead: the session
  name is in the socket filename, the listener's inode is the row in state `01` in
  `/proc/net/unix` (a busy socket has many rows), and the host is the ancestor of your pane
  shell holding that inode (`app/src/ctl.rs`). Before adding a required field, ask what
  has to be restarted for it to start working.
- **The host cannot tell a quit from a shutdown at once.** Both read as a shell with no
  agent, and clearing the resume line on that reading would lose every agent's place at
  each reboot. The host keeps the line, notes when the agent left (`AgentHere` in
  `app/src/host.rs`), and after ten minutes writes `agent_quit = true` beside it in the
  session file. An agent put to sleep has left too: ask `Host::asleep` first (#1675). A
  new host writes that file within milliseconds of starting, before the window reads it, so
  it takes a mark off only where it has itself seen an agent (`mark_quit`).
- **A scratch or hostless window has no pane id.** `TD_SCRATCH=1` and `TD_NO_SESSIOND=1`
  both report `pane_id: null`, so nothing keyed on the pane's surfaces directory works
  there (the comments board cannot save; `TD_WORKBENCH_DEMO` seeds nothing). Exercise the
  file transport with a second session host (`serve --session <key>`); for a scratch rig,
  isolate with `XDG_STATE_HOME=<tmp>` and put surfaces on the bench with
  `ctl --pid <win> mcp on`, `mcp writes on`, then `mcp rpc` calling `present_surface`.
- **A closed tab's terminal outlives the tab, and the layout records it.** Closing a tab keeps
  its pane alive for undo; the saved layout lists such panes under `closed` with wall-clock
  deadlines, and an attaching window hangs them up through `still_closed()` rather than
  adopting them as nameless tabs. A moved clock reads as expired, which adopts rather than
  kills. The fingerprint if it recurs: name, group and note gone while cwd and resume survive.
- **A launch lands where it was pressed.** LAUNCH AGENT starts the agent in the pane it was
  pressed on (`launcher::landing`): only a pane at a prompt is typed into, and an unknown mode
  never falls through to a write. Every new tab comes through `open_tab(restore, Seat)`;
  `ctl adopt` stays loose on purpose, since a terminal sent by another session is not part of
  the project this window is showing. When a comment claims to be the only place something
  happens, grep it.
- **Twin leaves on one pane id draw only the launch line.** A restored pane showing nothing but
  its echoed `claude --resume <id>` was two leaves of the saved layout naming one `pane_id`: one
  host pane has one sink, so one twin freezes. Check
  `grep -n '^pane_id' <session file> | sort | uniq -c` first; the agent is alive. A save now
  drops a pane id an earlier leaf already claimed. Never close either twin on an old build: a
  hangup kills the shared terminal.
- **A repair is not a birth.** When the divergence guard re-snapshots a pane, the replacement
  view adopts the old one's `pane::Presentation` (theme, name, logo, note, and its birth time,
  which drives the one-shot CRT ignition and nothing else), so a repair does not flash or reset
  the pane. The guard's retry rule is the pure `repair_step` (take, give up, hold, re-armed only
  when the pane agrees with the host again), not a cooldown: a 45-second cooldown under a
  30-second `GUARD_PERIOD_SECS` re-snapshotted forever. Without the window's log, count repairs
  from outside by the window's socket inodes: one opened and one retired in the same sample.
- **A repair must not need the other process upgraded.** The window bounces and the host does
  not, so a window-side repair that depends on a change in `host.rs` from the same branch is
  wrong against every running host. Before shipping anything in `main.rs` that calls
  `spawn_pane`, `close_pane` or a host verb, ask what the old host does with it, and find the
  form that needs nothing from the far end.
- **A repair on one side of the session file can be undone by the other.** The window's
  `dedupe_resumes` runs on every save, and the host's checkpoint (`fill_leaves`) wrote each
  captured recipe into every leaf with its pane id, undoing it on the way to disk. When a bad
  value survives restarts, ask who else writes that field before concluding the file is stale.
- **A blank tab can shadow a live terminal.** A saved layout can name one host pane from several
  leaves; the first gets the terminal and the rest paint nothing, and closing a blank one tells
  the host to close the shared pane. Check `grep -c '^pane_id'` against the unique count before
  touching anything. Ask the host instead of inferring: its socket
  (`session-<key>.sock` under `$XDG_RUNTIME_DIR/terminal-delight/`) answers
  `{"verb":"hello","proto":1,"kind":"tool"}` then `{"verb":"list-panes"}` with each pane's id,
  geometry, `ended` and resume line, with or without a window attached.
- **`hangup()` is the only place a terminal dies.** Every destructive verb (close tab, close pane,
  the bay) moves the pane into `hold::Trash`, whose ownership keeps the shell running;
  `end_held` calls `hangup` when a holding is evicted or expires. The written exception is the
  last tab, which quits the window. Putting a pane back needs its seat recorded before the
  removal erases the parent split: anchor on the sibling subtree plus side, direction and
  ratio, and say where it landed (`Landed`).
- **Nothing records where a pane came from.** The host's session log stays empty, a window's
  stdout and stderr go to `/dev/null` when the compositor launched it, `SpawnPane` carries no
  origin, and the backup ring holds seconds. What `/proc` can still answer: when a shell
  started, its cwd, which host owns it, and whether a recipe was typed (an agent child about
  two seconds after the shell is the recipe path). `CLAUDE_CODE_SESSION_ID` in a pane's
  environment is not that pane's session; the host hands its own to everything it spawns.
- **Know which process your code runs in.** The window upgrades by relaunching; the host only by
  dying, which ends every terminal it holds. `app/src/gridwire.rs` runs in both:
  `encode_snapshot` and the authoritative `grid_hash` in the host, the replica check in the
  window. A window-only deploy of an encoder fix changes nothing, and a `grid_hash` change
  makes the two ends disagree. Before installing, check
  `git diff --quiet <host sha> <window sha> -- app/src/gridwire.rs`; the protocol version does
  not cover this.
- **A per-session fact both halves need lives beside the socket.** `TD_TAG` is minted by
  `hostproto::session_tag` into `session-<key>.tag` next to the host socket (created new,
  mode 0600, by whichever side asks first); the host stamps it into each pane and the window
  adopts it at attach (`surfacefeed::adopt_tag`). Any future fact both need across an upgrade
  follows the same pattern; a field on the hello reply is absent against every older host.

## Screen text and wrapping

- **A screen row has three wrap shapes.** Claude Code's own wrap sets no `WRAPLINE`, runs to
  the last column and carries on two spaces in; the terminal's soft wrap sets the flag and
  carries on at column 0; and after the pane grows, the alternate screen is not reflowed,
  so the row ends in blanks and only the flag (on the cell where it was set) says it
  carries on. Give a screen rule the wrap flags beside the rows
  (`handover::handover_rows(rows, wraps)`), and refuse a link that reaches the edge with
  nothing found to carry it. Photograph such a feature in a window resized during the run.
- **Claude Code runs fullscreen here, so scrollback holds no reply.** `"tui": "fullscreen"` in
  `~/.claude/settings.json` puts every Claude pane on the alternate screen: TD's scrollback
  for it holds nothing older than the screen. A feature that reads agent output off the
  terminal gets one look while it is on screen: read on the one-hertz loop that walks agent
  panes (`latch_asked`) and keep what you see, or read the transcript. And any guard that
  switches a feature off on the alternate screen switches it off in every Claude pane:
  exempt agent panes (`!self.mode.is_agent()`), and test with `printf '\033[?1049h'` and a
  pane running as Claude.
