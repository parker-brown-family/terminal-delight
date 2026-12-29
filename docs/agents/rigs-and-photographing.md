# Rigs, demo windows and photographing

How to see your own change in a real Terminal Delight window without touching
Parker's desk. The machine-wide rule (no test may open a window on his desktop;
programs an agent opens go through `agent-gui`) is in the global agent rules; this
page is what is specific to TD.

## Demo and scratch windows

- **A demo or scratch window never shows the left bar.** `left_bar_visible` in
  `app/src/main.rs` returns false for any scratch or demo window before it reads the
  state file, so `TD_DEMO_STATE` cannot verify anything in the left bar, whatever the
  state says. Check whether the surface you want to shoot is gated on the window kind
  before staging a capture; for left-bar work use a normal window (see the rig
  below).
- **A screenshot shows how a state looks, never what it defaults to.** A window on a
  visible workspace takes whatever clicks land on it, and a surface mid-interaction is
  pixel-identical to a wrong default. Assert the at-rest state in a test (for the
  bench: `Bench::new()`, apply `surfacefeed::demo_surfaces()`, assert the resolution).
  When a capture disagrees with the source, put a print in the draw path before
  re-reading the logic.
- **The left-bar rig is a real window on its own session.** `bash scripts/td-rig.sh seed rig-<name>`
  (with `--shut`, `--cwd DIR` or `--layout FILE`), then `launch rig-<name> [VAR=value…]`,
  `shoot rig-<name> <out.png>`, `kill rig-<name>`, and `list` for leftovers. `launch` starts
  a real window on Parker's live desktop (`setsid env … "$bin"`), with no private display:
  run it only when he has asked for the seat, or through `agent-gui`. Keys must start
  with `rig-`, so the rig can never touch a numbered session. `launch` passes capture hooks
  through (`TD_TRAY_DEMO`, `TD_OSD_DEMO` and the other `TD_*_DEMO` variables), the
  environment-only door to states that need a gesture. `kill` stops the window and host by
  pid and names any survivor. The binary is the worktree's release build, else the
  launcher; `TD_BIN` overrides. Run it as `bash scripts/td-rig.sh` (lean-ctx refuses the
  `./` form), and point the layout's panes at real worktrees with `--cwd`.
- **The attention rail's Ctrl+Shift+N is a toggle.** In a rig that answers several cards,
  open the rail once and press `y`/`n` for each; sending the chord per card closes it on
  the second. The `TD_*_DEMO` render hooks reopen their surface every frame, so a rig can
  never show Esc closing that surface itself.
- **A staged window is a process on a person's desk.** It can land on the output Parker is
  using, take focus and his keystrokes, and its launch log can read
  `launching — claude …`: a real agent he then talks to. Read the launch log before
  seeding anything, and kill the window if it launched an agent. Say what a staged window
  is showing before it appears: a demo state pinned open (such as `TD_BAY_DEMO=1`) reads
  as a regression to anyone who sees the window before the reply. Tear down the process,
  the session's surfaces directory and `$XDG_RUNTIME_DIR/terminal-delight/ctl-<pid>.sock`.
  Prefer the private display rigs, which open nothing on his desktop.
- **A fresh instance settles a look faster than measurements.** Its own `TD_SESSION` and an
  empty `XDG_CONFIG_HOME` is a fresh install; for a look or feel, stage one and let the
  measurements inform rather than decide.
- **A throwaway window needs its own `TD_SESSION`.** Without one it attaches to session 1's
  running host and spawns a real pane inside Parker's live session. Copy the shape of
  `scripts/workbench-smoke.sh`: `scripts/lib/private-display.sh` gives the run a display
  nobody can see and homes of its own, and `private_end` stops everything the run started,
  known by its runtime folder and never by a program's name. A script that needs the
  compositor itself uses `scripts/lib/hidden-window.sh`.
- **The five document checks need no desktop**: `doc-open`, `doc-send`, `doc-md-notes`,
  `doc-notes` and `doc-split` call `hidden_private`, which gives the window an X display and
  settings of its own. A call that has to come from an agent goes through `stand_in_agent` and
  `as_agent`: who asks is read from the process tree, so a script in no pane is nobody. Frames
  are drawn in software there. Run two at a time.
- **A rig's picture must be checked for being a picture.** A window on a display with no
  window manager is not drawn until something gives it a size, so `workbench-smoke.sh` said
  "ok" five times over five black photographs on 2026-12-28. `private_window` sizes it and
  `private_shot` fails on one flat colour.
- **A window on a new cache starts the usage collector, and that reads every transcript on
  the machine.** Seven staged windows left twenty of them running after they were closed.
  `private_homes` puts a stand-in on the window's `PATH`; a rig of your own does the same.
- **Launching a TD instance to see your own work is allowed.** Parker (2026-09-18): "the rule
  is basically always allow". Launch it cleanly: its own `TD_SESSION`, and, under the
  machine rule that no test opens a window on his desktop, on a private display or a
  hidden workspace. Never cut the live session over to a test build to look at something,
  and never restart the session host.
- **Photograph every state the change touches.** A fix to a resting geometry moves the element
  where nothing was ever checked, and gesture states are the ones nobody photographs. The
  `TD_*_DEMO` hooks force one state open at render time; add one when the state you change
  has none (`TD_BAY_DEMO=<0..1>` pins the trash bay). Shoot every value an animation passes
  through, not only the endpoints, and measure columns rather than trusting the eye
  (ImageMagick `txt:` output; detect a change in either direction, since a line on a dark
  panel is often darker than the panel).
- **Stage a question round with no agent.** The bench's channel reads
  `inbound.jsonl` in the pane's surfaces directory, and delivery is not gated on agent mode,
  so a shell pane builds a real round: a `question` record carrying every question, then a
  `waiting` record (without it `channel::route_for` falls to keys and presses come back as a
  sentence). `mkdir -p` the pane directory first, since a shell pane writes no beacon. Drive
  it with `terminal-delight ctl bench on` and `terminal-delight ctl bench choose N`. Read the
  new window's log before seeding: a fresh window once launched a real Opus agent and took
  Parker's screen and keystrokes.
- **`send_shortcut` drives a hidden window's keys, and types.** `mods` and `key` are both
  required (`mods = ''` for a bare key; key names are xkb keysyms, `key = 'space'` for a
  space). Chords a hidden TD answers: Ctrl+Shift+A opens the wall (Escape closes it),
  Ctrl+Shift+N the attention queue, Alt+K flips terminal and workbench, Ctrl+PgUp/PgDn tabs.
  The document square's notes are driven over the control socket
  (`ctl --pid <win> doc scroll|note add|concur|save|notes`); nothing on the socket types into
  an agent, on purpose. To prove a key does not leak to the PTY, launch with
  `TD_HOST_SHELL=<script>` that logs every byte in raw mode, and run a control first (Return
  must log `0d`).
- **`TD_DEMO_STATE` shows a persisted visual feature in real pixels.** Hand-write a state
  TOML in a session file's shape with the field the feature persists, then launch
  `setsid env TD_DEMO=1 TD_DEMO_STATE=<path> terminal-delight` hidden. Every pane gets the
  frozen lorem emitter, the window claims no session and never saves, and it boots through
  the restore path, so the persisted field is exercised with no gesture. A demo window is
  force-hidden from some chrome; check the feature's visibility function for a
  `scratch || demo` early return before staging.
- **Sweep the TERMINIMALIST skin before any cutover.** The skin least like the default breaks
  first and is the one a quick sweep skips: it spells glyphs as words
  (`Skin::text_controls`), so `sk.control(glyph, word)` in a fixed-width slot spelled the
  Settings book's page names two letters a line. Never put `sk.control` in a fixed-width
  slot without a text-controls branch, and run the new surface's rig in that skin too.
- **A sterile demo needs every XDG variable, not only HOME.** `XDG_CONFIG_HOME` and friends
  are set in this machine's environment, so `HOME=<scratch>` alone still reads Parker's
  config; keep a sterile home at a neutral path (under `/var/tmp`, where mise's parent
  search finds no real config). A mock agent must own the foreground (`setpgid`,
  `tcsetpgrp`, process name `claude`) or the pane classifies as a shell. Stub
  `notify-send`, `xdg-open` and `uwsm-app` on the rig's PATH. A film layout states
  `crt = false` explicitly, because a grade with no `crt` key reads as CRT on. Nested mpv in
  a pane is capped at 15 fps, or it outruns the host's per-window queue. Method and numbers:
  `docs/plans/rio-homepage-video/00-status.md`.
- **Prove a first run on a scratch home.** A clean first run is `env -i HOME=<scratch>` with a
  private `XDG_RUNTIME_DIR` (bwrap will not do: no_new_privs stops setuid fusermount for the
  AppImage), launched with `hl.dsp.exec_cmd` on a `special:` workspace. Stop only processes
  whose `/proc/<pid>/environ` carries that HOME. Judge looks from a photograph of a visible
  monitor, not `grim -T` of a hidden window, which speckles translucent surfaces. On a
  locked machine nothing draws: measure instead (a program in a pane asks OSC 10/11 for the
  real colours), and never go around the lock.
- **A demo instance is hosted under its own session key.** To show a new build beside Parker's
  window, launch through Hyprland's `exec_cmd` with the hotkey's `CLAUDE_*` scrub and
  `TD_SESSION=<fresh key>`, not `TD_SCRATCH=1`: a scratch, seeded or `TD_DEMO_STATE` launch never
  hosts, so its panes carry no `TD_SESSION`/`TD_PANE_ID`/`TD_TAG` and the agent channel has
  nowhere to write. It tiles onto the focused monitor's active workspace. `ctl bench` verbs
  target the focused pane, so read the `ok pane N` reply back.
- **A launched process inherits the agent's identity unless the line scrubs it.** A window
  relaunched from an agent's shell with no scrub carried eleven `CLAUDE_*` variables, including
  `CLAUDE_CODE_CHILD_SESSION=1`, so every terminal opened from it would have kept no
  transcript. Copy the scrub from the hotkey binding (`env -u CLAUDE_CODE_CHILD_SESSION -u
  CLAUDE_CODE_SESSION_ID …`) and verify after the relaunch:
  `tr '\0' '\n' < /proc/<window pid>/environ | grep -c '^CLAUDE'` must be 0.
- **The bench is drivable from a script.** `terminal-delight ctl --pid <win> bench probe` prints
  every zone with its flat rectangle and hit, plus the text runs that carry links;
  `bench click|hover X Y [alt|ctrl|ctrl-alt]` sends a real pointer event through the pane's own
  handlers, with X and Y flat as the probe prints them (the verb bends them through the tube).
  `scripts/bench-doc-check.sh` runs the click, Alt-hover, Alt-click and Ctrl+Alt set in a window
  on a private display. Before saying a bench gesture works, run it live: unit tests and source scans had passed
  for three changes Parker could not see. `bench hover … alt` is also how to hold Alt over a
  hidden window, which `send_key_state` cannot reach.

## Hidden windows

- **Launch hidden, photograph by window, drive without a pointer.** Copy
  `scripts/doc-page-soak.sh`'s own launch: `hl.dsp.exec_cmd` with
  `workspace = "special:<name> silent"`, `render_unfocused = true`,
  `no_initial_focus = true`, and its own `TD_SESSION` in the launch script.
  `hyprctl clients -j` gives each window a `stableId`, and `timeout 10 grim -T <stableId> out.png`
  captures that one window on a special workspace. `terminal-delight ctl --pid <win> adopt --cwd <dir> --run "<command>"`
  opens a pane running a probe script; `ctl doc here <path>` and `ctl doc scroll <px>`
  drive the document square. Hover and in-document clicks stay unverifiable this way.
- **A rig window spawns a host from its own binary, which is not what Parker runs.** To
  test the live pairing, start the old host first (`setsid <old binary> serve --session <name> &`,
  wait for its socket), then launch the new window on the same `TD_SESSION`. Clean up
  the window pid and the host: the host is systemd-parented and outlives the window.
  Give the rig its own `XDG_CONFIG_HOME` when it needs different settings, with
  `xdg-open` and `uwsm-app` stubs first on its `PATH`.
- **A fresh session comes up flat.** It does not inherit Parker's per-pane grade, so a
  CRT change looks like nothing. Launch with `TD_MCP=1 TD_MCP_WRITE=1`, run
  `ctl mcp on; ctl mcp writes on; ctl mcp expose all`, wait about three seconds, then
  set `warp` and `crt` on `outer` through `set_pane_config` with `ctl mcp rpc`. Read his
  real values first with `get_pane_config`.
- **An agent's tool shell has no Hyprland signature.** Claude's Bash tool lacks
  `HYPRLAND_INSTANCE_SIGNATURE` (a pane's shell inherits it from the window), so every
  hidden-window rig dies at launch with "hyprctl refused". Export it for the run with
  `export HYPRLAND_INSTANCE_SIGNATURE=$(ls -t /run/user/1000/hypr/ | head -1)` and check
  `hyprctl version -j` answers. Point rig output at `~/.cache/<task>/` and set `TMPDIR`
  there, because `/tmp` has a per-user quota that other sessions fill.
- **A rig that widens MCP over the socket launches its window with `TD_MCP_SCRIPTED=1`.**
  Otherwise `ctl mcp on`, `writes on` and `expose all` answer `err`: global MCP policy
  is a person's choice on the Threshing Floor.
- **A sleeping output cannot be photographed.** Read
  `hyprctl monitors -j | jq '.[] | {name, dpmsStatus, activeWorkspace}'` before staging
  anything. With outputs asleep, region capture (`grim -g`, the `td-rig.sh shoot` path)
  hangs, and per-window `grim -T <stableId>` of a hidden window has both worked and hung,
  so assume no photograph is available. Give any `grim` a timeout shorter than whatever it
  shares a clock with, `pkill -x grim` afterwards (a hung grim blocks the next), and check
  the window is alive before the shot; `scripts/contract-check.sh` does all three. On the
  Lua Hyprland, `hyprctl dispatch dpms on` is a syntax error.
- **Never probe Hyprland on the live session.** Speculative `hyprctl` syntax surfaces as
  error toasts on Parker's desktop, and a dispatcher called with `{}` can act on whatever is
  focused (`hl.dsp.window.float({})` floats his pane). On the Lua Hyprland the classic
  `hyprctl dispatch …` forms are inert or syntax errors and there is no "view workspace"
  dispatcher, so a window cannot be placed by those. To start a window off-screen, use
  `hl.dsp.exec_cmd` with a rule table onto a `special:` workspace, as
  `scripts/lib/hidden-window.sh` and `scripts/doc-page-soak.sh` do.
- **dpms is not presence.** Both outputs have read `dpmsStatus: false` while Parker was
  using the machine. Read `hyprctl activewindow -j` too: a focused window that is not yours
  means somebody is working, so skip the photograph and say so.
- **Seeding a hidden window through its session file.** Write
  `~/.config/terminal-delight/sessions/<session>.toml` before launch, and it must carry
  `active = 0`: `StateFile.active` has no serde default and a parse failure is swallowed
  (`load_state` falls back to default), so the window opens one fresh pane and saves over
  your file with no log line. Shell panes are absent from `list_panes` until
  `ctl mcp expose all`. An agent shell lacks `WAYLAND_DISPLAY`, so `grim -T` fails with
  "failed to create display" until it is exported.
- **Judge the Threshing Floor's cards in a real window.** gpui test fonts are far smaller than
  real ones, so no bounds test catches real crowding. The rig is
  `docs/plans/threshing-floor-cards/evidence/floor-rig.sh`: a hidden window with a seeded
  session (`war_org`, `[[war_orgs]]`, `[[lines]]`, leaves with `seat = N`) and
  `TD_THRESHING_FLOOR_DEMO=open`. An outside MCP caller cannot reach a seated pane; have the
  seated pane announce its own work by writing surfaces into its mailbox.
- **A private X display needs software Vulkan and a resize.** For a capture when the monitors
  are off (where `grim -T` on a hidden window times out): Xvfb on its own `DISPLAY`, private
  `XDG_CONFIG_HOME`/`STATE`/`DATA` and its own `TD_SESSION`, and lavapipe as the Vulkan driver
  (`VK_ICD_FILENAMES` at an `lvp_icd.json` with an absolute library path): on NVIDIA, TD draws
  black on Xvfb. The first frame needs a window-size nudge (1400x899 then x900), and frames
  mid-animation can come back black, so take a burst. `TD_SKIN` takes a skin file; to pick by
  name, seed `skin = "<name>"` in the session file. Unset `WAYLAND_DISPLAY` so nothing opens
  on the live desktop.
- **Never stage a window on the desktop Parker is using.** A test window tiles into his active
  workspace; `hl.dsp.window.{float,resize,move}` ignore a `window=` argument and act on the
  focused window; `focus({monitor=…})` can answer `ok` and not move; and a monitor shot then
  captured his own screen. Use a hidden window or a private display, or verify numerically and
  say the look is unverified. If anything of his was captured, delete it and say so.
- **A live-window check runs on a hidden workspace, and proves it drew.** Launch the test window
  with `hl.dsp.exec_cmd(…, { workspace = "special:<name> silent", render_unfocused = true,
  no_initial_focus = true })`; `render_unfocused` keeps frames coming on a hidden workspace,
  without it the window never paints. Check `hyprctl clients -j` that it landed there and kill
  it at once if not; have the app log when it actually drew and fail a short count; run a
  control that should fail; clean up the window, its host, and the session's files and backups.
  `scripts/doc-float-soak.sh` is the worked script.

## The glass and GAUGES

- **An open tray flattens the glass, so shoot the tray and the glass separately.** Any open
  menu, GAUGES included, is in the `warp::set_suppressed` list, so the CRT pass is off
  while it is open; `TD_OSD_DEMO=crt` (which opens the outer tray at its CRT section) can
  show the sliders but never their effect. One launch for the readouts, one without for
  the glass. Before any CRT-effect photograph, compare a frame against a control with
  `magick compare -metric AE`: a near-zero count means the pass did not run.
- **The rig's seeded session carries a flat warp.** The session file `scripts/td-rig.sh seed`
  writes has a top-level `warp = 0.0` (the old global dial), which beats the grade's warp
  in a hand-written layout. Delete that line when the shot needs the tube; glare only
  draws on a bent tube.

## Measuring a pane

- **Read a pane's width off its pty.** `stty -F "$(readlink /proc/<agent pid>/fd/0)" size`
  gives another pane's exact rows and columns; the MCP `grep` verb trims trailing padding,
  so it gives the text, never the width. A pane opened by `ctl adopt` is born about 100
  columns wide and resized once the layout settles, so a rig script must redraw on
  SIGWINCH (`trap draw WINCH`) rather than read `tput cols` once. A fixture for wrapped
  agent output needs Claude's two-column margin.
- **tmux is a headless screen for a TUI.** To see what a program draws at a given width, replay
  its input into a private tmux of the pane's size (`tmux -L probe new-session -d -s p -x 48
  -y 32 "bash -i"`, then `paste-buffer -p` for a bracketed paste and `capture-pane -p`, then
  `kill-server`); `-L` keeps the user's own tmux out. It also serves as a third opinion when
  rio-vt and the reference core disagree (`set -g window-size manual` before
  `resize-window`), though not on REP or invalid UTF-8, which tmux handles its own way.
- **A blank pane is usually a size lie.** Panes that looked crashed were live agents drawing
  into a pseudoterminal smaller than the pane. Before reading any code, ask whether the
  processes are alive (`ps --ppid <host pid>`) and what size the kernel thinks they are
  (`stty -F <tty> size` on `/proc/<pid>/fd/0`): the kernel is the witness with no stake.
  Size does not predict a divergence-guard report; that link was claimed once and fell to a
  second sample.
- **A region shot is whatever is in the region.** A `grim -g` shot by window geometry photographs
  that screen rectangle, not the app: one captured a floating document of Parker's instead of
  the bench. Before reading a shot for defects, confirm the app's own chrome is in it at a
  readable size; if anything else is in it, delete it at once and say so.
- **A per-pid CPU sum cannot see a fork storm.** Summing `utime+stime` over `/proc` read 9% busy
  while `/proc/stat` read 99.7%: short-lived processes exist between samples. Read the
  aggregate twice and subtract (`processes` over the interval is forks a second). A sampler
  that forks per pid becomes the load it measures, and a thread named `PTY reader` has a space
  inside its comm, so parse `/proc/<tid>/stat` from the last `)`.
- **A number about TD belongs to the build it was measured on.** Builds swap under a long session
  (five clients in one afternoon, the host replaced once). Before publishing a number about a
  running program, read `ls -l /proc/<pid>/exe` and state the build beside the figure;
  re-find the window and the host by pid each time; read a flag's meaning from the installed
  build's tree, since a default can invert between measurements.
- **Check the rig before the subject.** A run that fails identically twice is usually the
  instrument: a background job that prints nothing is reaped by its runner on a fixed clock,
  and reads as a hang at the same cycle. Stream progress to stdout. Before quoting a log, check
  the writer is still making progress (`ps -o stat,etime,time,wchan`; zero CPU after hours is
  abandoned) and that the log is newer than the code it describes.
- **Proving a change is live without looking.** Launch the window with stderr to a log
  (`hyprctl dispatch 'hl.dsp.exec_cmd([[sh -c "exec env … <binary> >>window.log 2>&1"]])'`,
  a dated marker line first); watch the asset the code should read with `inotifywait -m -e
  open`, never trusting atime under `relatime`; use a file's mtime as the witness that a timer
  fired. `ctl` survives a window bounce where an agent's MCP relay does not:
  `terminal-delight ctl mcp rpc '<full JSON-RPC envelope>' --pid <window>` reaches every MCP
  tool, and a bare `{"method":…}` answers `mcp-none`.
- **Never type into the desktop.** `wtype`, `xdotool`, `ydotool` and `wl-copy` act on whatever
  has focus and on Parker's clipboard. Address a window by pid with `ctl --pid <N> bench
  type|say|choose` or `adopt`; if a gesture has no verb, say the surface is unpressed.

## Driving a window from a script

- **A press's reply predates what the press caused.** `ctl bench click X Y` answers with the
  pane's state before gpui routes the events the press emitted (a press on a page's video
  opens the clip after the reply), so a retry keyed on the reply presses twice. Read state
  with a harmless `ctl bench hover 3 3` before each press and stop when it shows the
  result; `ctl bench probe` lists the square's zones to aim at.
- **A UX pass needs a mouse tour as well as a sweep.** A photograph sweep misses motion, focus
  and click paths. After a sweep, tour each new surface by mouse on the private display in
  Parker's look and one built-in design: click every control, type into every field, go
  Back from every step, press outside an open card. Measure motion as a box edge's y in two
  frames, not by eye. xdotool drags on lavapipe need about 0.6 s between steps.

## Stand-in agents

- **A resume line names its stand-in by absolute path.** A layout's `resume = "claude …"`
  in a rig starts the real Claude Code, because the pane shell's rc puts it ahead of the
  rig's `bin/` on PATH. In any `resume`, `TD_SEED_RESUME` or `ctl adopt` line, give the
  stand-in's absolute path (it still classifies as Claude). After a rig run, check
  `~/.claude/projects` for directories named after the rig's cwds: if any exist, a real
  agent ran.
- **A rig window that ends can leave its agents running.** Pane shells and real agents can
  outlive a hidden rig window, reparented to `systemd --user`, for days. End every rig run
  with a sweep: every `/proc/*/cwd` under the rig's output directory, check each one's
  `TD_SESSION`, stop it by pid (helpers may need KILL), and print what was stopped. A
  different session's rig is not yours to stop.
- **A rig's end marker is a word the content cannot say.** A rig waiting for `done` in a log
  the subject writes ends when the subject says done. Use tokens such as
  `ALL-ASKS-FINISHED`, and before theorising about pipes or signals confirm the window is
  still alive (`ps -o ppid=` on the child).
- **A shell pane cannot photograph an agent feature.** `scripts/workbench-smoke.sh` stages
  only shells, so anything gated on the pane being an agent is invisible to it. The stand-in
  is a real executable named `claude` (`PaneMode::classify` reads the process name; a
  `#!/usr/bin/env bash` script reports `bash`), started as a child of the pane shell
  (`TD_SEED_RESUME=<absolute path>` or `ctl --pid <win> adopt`), never as the shell itself.
  It paints the exact shapes the readers look for and writes surfaces through the file
  transport. For anything that reads the conversation, `scripts/reader-check.sh AGENT=<transcript.jsonl>`
  gives the window a scratch `HOME`, lays a copy of the transcript there and runs a stand-in
  whose command line says `--resume <id>`, so it binds at `Declared` with no real
  conversation in reach.
- **A shim on PATH loses to the pane shell's own rc.** The rc rebuilds PATH and appends the
  inherited part last, so a bare `claude` starts the real Claude Code and the rig passes by
  luck. Spell the shim absolutely, assert which binary is running via `/proc/*/cmdline`,
  and kill the host (`serve --session $TD_SESSION`, parented to `systemd --user`) as well
  as the window, skipping your own pid.
- **Launch a rig window as its own single Bash call, with `disown`.** Sharing the call with
  other statements has exited 144 with no window.
- **A stand-in must own the terminal's foreground.** `host.rs::classify_foreground` reads the
  foreground process group: if it is the pane's shell pid the pane is Shell, whatever the
  process is called; otherwise `comm == "claude"` or a command line containing `/claude`
  makes it Claude (likewise Codex). A stand-in exec'd into the shell stays Shell. Run it as
  a child that calls `setpgid(0,0)` and `tcsetpgrp(0, getpgrp())` (ignoring `SIGTTOU`)
  before printing. With `scripts/skin-atlas.py`, overwrite `<out>/fixture-shell` to run it
  as a child.
- **A stand-in paints after its pane is classified.** TD scans a pane for questions only
  after the host classifies it as an agent, so a screen painted once at launch is never
  read. `printf '\033[?1049h'; sleep 3; while :; do <paint>; sleep 3; done`.
- **The hidden stand-in rig.** For an agent-pane feature: a stand-in named `claude` typed into
  the first pane by `TD_SEED_RESUME=<absolute path>` (which also makes the window a scratch
  window: no host, no pane ids), launched hidden with `hl.dsp.exec_cmd` onto a `special:`
  workspace with its own `XDG_STATE_HOME` and `xdg-open`/`uwsm-app` stubs first on PATH. Find
  it by binary (`readlink /proc/<pid>/exe`), not title; drive keys with
  `hl.dsp.send_shortcut({ …, window = 'pid:<pid>' })`; photograph with
  `timeout 10 grim -T <stableId>`; resize with dispatchers that name their own target. A
  hidden window still cannot take a click: cover click paths with harness tests
  (`pane::behaviour`).
