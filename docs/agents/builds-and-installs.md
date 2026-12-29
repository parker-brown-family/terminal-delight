# Builds, installs, worktrees and the live window

Terminal Delight runs as two processes: a session host that owns every terminal
and survives, and a window that can be rebuilt and swapped. Parker's own window
follows the integration branch through `td-wave-follow`. This page is what to know
before you build, install or swap anything on this machine.

## Worktrees

- **Some worktrees are infrastructure.** `~/Work/td-consolidate-lab/td` is the wave
  follower's build checkout (`$LAB/td`); it is detached and idle, so it looks
  abandoned, and a 2026-11-10 sweep by "clean and pushed" removed it and broke every
  follower tick. Before any worktree sweep, list what services name
  (`grep -rhoE '(/home/parker|\$HOME)/Work/td-[^ "]+' ~/.config/systemd/user ~/bin ~/.local/bin`)
  and exclude those paths; afterwards run `td-wave-follow --check`.
- **Build from `app/`.** There is no `Cargo.toml` at the repository root; every cargo
  command and gate runs from `app/`. gpui and its crates are path dependencies on
  `../../zed-upstream` relative to `app/`, so a worktree builds against whichever
  `zed-upstream` sits beside it.
- **A fresh worktree is a cold build of about 23 minutes** (check about 11, test about
  12 more). Start the gates in the background on the pristine tree right after
  creating it and write code while it compiles.
- **Warm a new worktree by reflinking a sibling's target.** `/home` is btrfs, so
  `cp -a --reflink=always <warm worktree>/app/target <new>/app/target` copies tens of
  gigabytes in seconds with no new disk. Then delete the copied incremental caches
  before the first cargo command (`rm -rf <new>/app/target/debug/incremental`): they
  belong to the other tree and have crashed rustc. A reflinked target only helps
  beside the same `zed-upstream` it was built against; check that the container's zed
  carries the renderer API the branch needs.
- **A shared `CARGO_TARGET_DIR` serves another worktree's test binary.** Cargo reports
  the build fresh and runs a binary compiled from a different tree; whole modules have
  silently gone missing from a green run this way. Use an isolated target to iterate.
  If you must share one for a single build, run `cargo clean -p terminal-delight` first,
  and before quoting any gate, check the binary's test count against the source's
  (`cargo test --locked --bin terminal-delight -- --list | grep -c ': test$'` against a
  count of `#[test]` and `#[gpui::test]` attributes). A test gated on the
  `core-alacritty` feature is a standing gap of one; diff by name before calling a
  gap a stale binary.
- **The fastest warm start:** reflink only `app/target/debug` from a sibling on the same
  development line (`git merge-base`), run `cargo clean --locked -p terminal-delight`, and
  for work that does not patch the renderer, symlink the sibling's `zed-upstream` into the
  new container; the first `cargo check --locked --tests` then takes about a minute. A type
  error in an untouched renderer file right after linking means the line moved and added a
  patch: merge it before debugging.
- **A green count can come from someone else's build of your tree.** Two agents building in
  the same worktree into its own `app/target` can serve a binary without the test you just
  wrote, with a newer mtime than your source. `cargo test --bin terminal-delight -- --list`
  has to produce the binary, so it is also the honest compile check: reconcile the listed
  count against passed plus ignored, and refuse to quote a number that does not balance.
  Before reporting a compile error as a broken branch, check the commit rather than the
  checkout (`git show HEAD:<file> | grep -c '<symbol>'`): another agent may be
  mid-refactor in the shared tree.
- **Build what a script will launch with native cargo.** `cargo` run through lean-ctx's
  `ctx_shell` builds into a target under `~/.lean-ctx/build-cache/`, not the worktree's
  `app/target`, while both report `CARGO_TARGET_DIR` unset; a rig launching
  `app/target/debug/terminal-delight` then runs a stale binary while cargo said Finished.
  Build with native Bash from `app/`, and prove the binary holds the change:
  `strings app/target/debug/terminal-delight | grep -c '<a string only your edit added>'`.
- **Give each worktree its own Cargo target.** A shared target once returned another worktree's
  cached test binary, and a zero exit came from the wrong source. Use a separate
  `CARGO_TARGET_DIR` per worktree; if you copy a dependency cache, clean the application
  package before its first run, and check the test count against the source you expect.
- **Reports written untracked in a worktree get deleted.** `git worktree remove` refuses
  while untracked files remain, but `--force` deletes them, and ignored files go without it,
  with no warning and nothing in the reflog; removing a merged worktree is the correct act. Commit a report in the same turn or write it outside every worktree; before
  removing a worktree, read the `??` lines of `git status --porcelain`; copy another agent's
  untracked work somewhere safe rather than touching it.
- **Re-census before every destructive step.** Between a listing and the action that uses it, a
  sibling can create or edit anything. Re-run `git worktree list`, `git branch`,
  `du -sh ~/Work/td-*` and `git status` per tree immediately before each removal batch; a
  tree with dirty files modified in the last half hour is live, so leave it and name it; and
  `git worktree list` does not show a separate clone, so ask the disk.

## Swapping the live window

The swap script is `live-window-swap-05.py`, which lives outside this repository
(`td-wave-follow` names its path). It compares the window before and after, and its
after-check trips on several benign changes. In every case below the remedy is the
same: confirm host panes kept their pids, exposed panes match and the window runs the
candidate (`readlink /proc/<window pid>/exe` and its sha256), then repoint the
launcher by hand under the deploy lock.

- **Closed tabs live in the window, not the host.** `app/src/hold.rs` keeps a closed
  tab's shells for undo (one pane an hour, a group four hours, ten holdings at most)
  inside the window process; the saved layout lists them under `closed`. Replacing
  the window ends them, so the swap preflight refuses while any are held.
  `--release-held <panes>` lets named panes go, and needs Parker's yes, naming the
  panes; never release them on your own judgement. Check each held shell for children
  first (`pgrep -P <shell_pid>`).
- **An expired hold hangs up its shells.** Past the undo deadline `sweep_trash` calls
  `end_held`, which hangs up the held terminals through the host. Until issue 1295 was
  fixed (closed 2026-11-18) the host kept such a shell alive and the next window adopted
  it, so a build older than that still shows the closed tab coming back. `td-wave-follow` treats such panes as `waiting-held` and waits
  forever until a person closes or releases them.
- **Benign after-check trips seen so far:** the person switching tabs during the check
  (`layout.active` moved); a tab closed or a split opened seconds after the candidate
  started; a pane woken since the last save (its resume line changes from the wake
  script to `claude --resume <id>`); a Codex resume line resolving from `--last` to an
  id; the window mid-move between monitors; and the first swap onto a build that
  changes Hyprland `border_size` for the running skin (geometry moves a few pixels).
- **A fresh session file does not mean the window saved.** The host rewrites
  `sessions/<key>.toml` from the last layout a window gave it, so a new mtime proves
  nothing. `Workspace::watch_the_save` (every 30 s) resaves on a mismatch and warns;
  `TD_SAVE_FORCE_SKIP=1` on a throwaway session triggers that warning in a rig. Before
  a swap, diff the live `list_panes` ids against the newest `backups/<key>/state-*.toml`:
  a live pane missing from the file comes back as a bare tab out of its project, so
  record its placement first. Find the window to replace by `/proc/<pid>/exe` or the
  MCP `instance.window`, never by `TD_SESSION` in its environment.
- **A screenshot is of a process, not of a repository.** A window resolves its binary at
  exec, and the launcher symlink moves under it. Before diagnosing anything from a picture
  or a spoken report, find the window's build:
  `ps -eo pid,args --no-headers | grep -E "td-[0-9a-f]{7}" | grep -v " mcp$"`, then
  `readlink -f /proc/<pid>/exe` for the window (no subcommand; `serve --session N` is the
  host). The tell: the symptom is a colour or shape your branch already changed.
  `terminal-delight skin --theme <path>` dumps every resolved ink from a given binary, so
  running it under two builds answers which one is being seen without a screenshot.
- **A staged swap command expires.** Between staging a build and the swap, the integration
  branch and the live window can both move past it. Before running or recommending a
  staged swap: `readlink ~/.local/bin/terminal-delight` and the window's
  `/proc/<pid>/exe`; `git merge-base --is-ancestor <staged-sha> <live-sha>` (if true, live
  is ahead and the swap is a regression); and grep the live binary for a long literal only
  your change introduced, with the pre-change build as a control (short strings can be
  stored as immediates).
- **A swap's after-check can fail on a swap that worked.** `live-window-swap-05` compares the
  layout strictly, so it reports "layout/settings changed" and rolls the launcher back when
  a pane woke since the last save (its resume line flips from the wake script to
  `claude --resume <id>`), when `--release-held` released a pane (issue 1518), or when the
  new build saves a field the old one did not. Diff `before-layout.toml` against
  `after-layout.toml` and `before.json` against `after.json` in the `--out` directory. If
  the host pid is unchanged, the window runs the candidate and only those differences
  remain, finish by hand under `/run/user/1000/td-land.lock.d`: check the digest, re-read
  the launcher, `ln -s <dest> <launcher>.swap-$$ && mv -T` it into place, and write an
  `activation-manual.json` receipt. Anything else is a real failure. A live held pane is
  the person's call; ask before releasing it.
- **A new saved boolean must not change an untouched file.** Skip serializing it when it
  holds its absent value, so the swap's persisted-settings check still matches: for a field
  whose absent value is false, `skip_serializing_if = "std::ops::Not::not"`; for one whose
  absent value is true, the opposite (`theme.rs` `crt` uses `default = "yes"` with
  `skip_serializing_if = "is_true"`), or an explicit `false` would be dropped and read back
  as true.
- **Host-side fixes wait for a host restart.** A window swap replaces only the window process;
  the session host keeps its old build. Pane resume lines are captured by the host
  (`host.rs` calls `session::capture`, which calls `agent_resume`), and so is pane
  classification, so their fixes stay inactive after a cutover, and a host restart
  restores panes from lines the old host saved. When reporting a cutover, name any merged
  change whose code runs in the host as waiting for a restart; the restart is Parker's to
  time.
- **The in-app updater swaps only when no host is stranded.** One rule decides every install,
  rollback and cold-start apply (`Sessions::allow` in `app/src/update.rs`): a swap may happen
  while hosts run only when the candidate has this window's wire fingerprint (`build.rs`)
  and every other session's host runs bytes this window or its host runs; otherwise it
  needs zero hosts alive. Never add a path that bypasses it. Any `app/src/vt` change counts
  as a wire change (`app/tests/wire_fingerprint.rs` guards the hashing). CI's `dev-build`
  job can raise a wire change to `Compat::Attested` with `scripts/wire-attest.sh` (old host
  capture replayed on the new build, plus mutated controls); attestations do not chain.
  `--build-info` prints the build's commit and dirty flag. Plan:
  `docs/plans/update-channels/00-status.md`.
- **The window is swappable; the host is not.** Pane shells are children of the session host
  (`serve --session N`), not the window, so a window can be rebuilt and swapped under live
  agents (`host.rs`'s `close_pane`: "This is the only thing that kills"). Never restart the
  host: its death takes every agent. Relaunch the window through Hyprland's `exec_cmd` with
  `TD_SESSION=1` in the command, never from an agent's shell (the window would inherit the
  agent's cwd and environment), and without the session the window may attach to another
  windowless host. Confirm by the "attached to … session '1'" log line; count panes from
  the session's saved backups (the `backups` folder beside the session file), not the host's children. Rehearse a risky swap first on a throwaway
  session with the host binary Parker runs, and `TD_GUARD_FORCE_MISMATCH=1` to prove the
  divergence guard's "agrees" line is real. A swap resets pane titles to `shell` until each
  program sets one again (issue 1117), so never read `shell` after a swap as unnamed.
- **The window and the host can be different builds.** The host outlives windows, so on any
  afternoon the window, the host and the checkout are three commits. Read both before
  reasoning about live behaviour: `pgrep -af '[s]erve --session 1$'` for the host (one host
  per session; match the session value) and `readlink /proc/<window pid>/exe` (the pid is in
  `$XDG_RUNTIME_DIR/terminal-delight/session-<key>.window`). The launcher symlink is only
  what the next launch gets. Before saying drift matters, check whether the change runs in
  the host at all.
- **Four read-only guards before bouncing a window by hand.** The window holds no
  pseudoterminals (`ls -l /proc/<window>/fd | grep -c 'ptmx\|/dev/pts'` is 0); a shared systemd
  scope is fatal only if it has a `MainPID` (`systemctl --user show <scope> -p MainPID`);
  nothing in the close path stops the host (only `hostctl`'s shutdown verb, or twelve idle
  hours); and the window you close is the one you mean (`hl.dsp.window.close()` takes the active
  window, so assert it in the same command). On Hyprland 0.56, `hyprctl eval 'hl.dsp…'` only
  constructs a dispatcher and closes nothing; `hyprctl dispatch 'hl.dsp…'` acts.
- **Focus by pid before closing.** `hl.dsp.window.close()` takes the active window, so a cutover
  focuses the window first, `hyprctl dispatch 'hl.dsp.focus({window = "pid:<pid>"})'`, and
  re-reads `hyprctl activewindow` in the same breath as the close. `hyprctl eval` answers `ok`
  to anything, so learn an `hl.dsp.*` signature by calling it wrong with `dispatch` and reading
  the error.
- **A value read once at startup belongs to whoever typed the launch line.** A relaunch from a
  different launcher drops environment the old window carried (the attention rail vanished
  that way; `TD_SPINE` is now on by default). Before any bounce, diff what the live process
  carries (`tr '\0' '\n' < /proc/<pid>/environ | grep '^TD_'`) against what the app reads, and
  count `env::var_os` reads as well as `env::var`.

## When the window is gone

- **If the window exited but the host lives,** `td-wave-follow` reports "window not
  swapped (no window running)" every tick, because it only swaps a running window.
  Repoint `~/.local/bin/terminal-delight` atomically under the `td-land.lock.d` mkdir
  lock (see Installing, below), then start the window the way the swap tool does:
  a launch script that runs the library binary under `env -i` with the desktop's
  variables, started by `hyprctl dispatch 'hl.dsp.exec_cmd("sh <script>", {workspace="1 silent",no_initial_focus=true})'`.
  Take the environment from a child of Hyprland (Hyprland's own environ lacks
  `WAYLAND_DISPLAY` and `HYPRLAND_INSTANCE_SIGNATURE`). Never start it from an agent's
  pane: it would live in that pane's cgroup and carry its `TD_*` identity. Confirm with
  `ctl ping --pid <new>`.
- **A window crash is a Rust panic TD records itself.** Look in
  `~/.local/state/terminal-delight/crashes/<ts>-<pid>.txt` (build, role, thread, panic site,
  backtrace) and the `PANIC on thread main` lines in `logs/window.log`; `coredumpctl` is
  empty. Read every record, not the newest: three crashes in a day were one panic across
  two builds. A `{closure#N}` frame inside `paint` is a panic while drawing, and a clamp in a
  paint closure whose bound comes from layout can panic on a zero-size frame.
- **Quitting every window does not restart the host.** The session host outlives its windows
  (with none attached it exits only after about twelve hours with no output). A host restart
  is `terminal-delight update restart-host --session 1`: without `--yes` it only says what
  ends, and with it the session is saved first. It asks that one host by its own socket, so
  the hosts other agents run beside it are untouched. When the wire format changed, use
  ⚙ CONFIG › UPDATES, "Restart everything now". Before either, collect each Codex pane's
  `codex resume <id>`. After a person follows a restart step, check the host's
  `ps -o etime,args`. Never end Parker's host yourself.

## Installing

- **An install is not a merge.** Installing `td-<sha>-<label>` and repointing
  `~/.local/bin/terminal-delight` makes a branch visible, not delivered; the next agent's
  cutover replaces it, and to Parker the feature vanishes. Merge first, then build from
  the merged sha.
- **Check what you are replacing, inside the lock.** After taking the lock, read
  `readlink ~/.local/bin/terminal-delight`, take its sha, and refuse unless
  `git merge-base --is-ancestor <that sha> <what you install>` says yes. If the launcher
  holds work only a branch has and that branch cannot merge yet, build a local merge that
  carries it and name the install so its label says both. A label is not evidence: some
  carry the binary's hash rather than a commit, and a Codex build may come from a
  separate clone with a manifest naming its source commit.
- **Prove the binary is the tree.** `strings <bin> | grep -c -F -e '<literal from yours>' -e '<literal from theirs>'`
  must count both, and the literal must come from shipped code: `#[cfg(test)]` strings are
  not in a release binary. A change with no shipped literal is proven by ancestry instead.
- **When reporting a cutover, say which build the launcher points at** and that a running
  window keeps its own build until it is swapped or restarted. If a feature "disappears",
  check `ls -l ~/.local/bin/terminal-delight` and whether its PR merged before re-reading
  the code.
- **Installed builds accumulate; prune with `~/bin/td-prune-builds`.** Every
  `td-<sha>-<label>` under `~/.local/lib/terminal-delight/` is a copy nothing removes. Run
  it dry, then with `--apply`: it keeps the launcher's target, every build with a live
  process (deleting one a session host runs breaks that host's re-exec), the newest
  rollback builds, and anything whose sha has left the repository.
- **Merged is not installed.** TD runs from `~/.local/bin/terminal-delight`, a symlink into
  `~/.local/lib/terminal-delight/td-<sha>-<label>`, and every pane in a window runs the
  binary that window started with; a new tile or a restarted agent session re-attaches to
  the same window and host. So a merged change is in nobody's window until a build of it
  is installed and the window is swapped (the wave follower does this when Parker is
  away). When the deliverable is a behaviour somebody will try, the reply says plainly
  whether it is in any window yet. Check both sides at once: the exe of every running
  build (`pgrep -f '[l]ib/terminal-delight/td-'`, then `readlink /proc/<pid>/exe`, counted)
  and `ls -l ~/.local/bin/terminal-delight`. `scripts/td-pane-tools.mjs` reports the build
  per instance. When `git diff --name-only <installed-sha> HEAD -- app` is empty, no
  rebuild is owed: the release build is reproducible. Diff all of `app/`, not just
  `app/src`: the binary embeds files from `app/assets`, `app/skills`, `app/palettes`,
  `app/skins`, `app/themes` and `app/ui`.
- **`scripts/land.sh <pr> <label>` is the hand landing chain.** It merges, runs the whole
  suite on the merged tree (nothing installs on a failure), builds, checks `--version`,
  installs as `td-<sha7>-<label>`, repoints the launcher and diffs the wire files against
  the running host's build. It never restarts a window. Run it from native Bash in a
  worktree of your own.
- **The live build can be a local preview on no branch.** Before installing a build from the
  integration branch, check what the launcher runs: it may be main plus an open PR, in no
  branch, and a build without that PR silently takes it away. `git log -1 <launcher sha>`
  and `git merge-base --is-ancestor <sha> origin/<branch>` first, and read
  `"$(readlink ~/.local/bin/terminal-delight)" --build-info`: stop on `dirty: true`, which is
  somebody's uncommitted preview.
- **Landing takes the mkdir lock, every time.** `scripts/land.sh` builds from the merged base as
  it stands when it runs, so two overlapping lands can install a build missing the other's
  merge; the script does not take a lock itself. Put the lock in the same command as the
  land, named for its holder, and release it in an `EXIT` trap:
  `until mkdir /run/user/1000/td-land.lock.d 2>/dev/null; do sleep 15; done`, then
  `mkdir /run/user/1000/td-land.lock.d/<your-name>`; release with `rmdir` of both. Wait for CI
  outside the lock. Take it even when you think you are alone. A background job that calls
  `gh` or `land.sh` starts with `export PATH=/home/parker/bin:$PATH` so it runs the account
  wrapper, not mise's `gh`.
- **Never reinstall the same sha under a running window.** Replacing `td-<sha>-<label>` with
  another copy of itself swaps the inode a running window uses, and `/proc/<pid>/exe` then
  reads `… (deleted)`; a script matching that string killed the new window. Compare inodes or
  an explicit list, never that string, and skip the install when the destination already
  matches. Before any swap, walk your own ancestry
  (`p=$$; while [ "$p" != 1 ]; do ps -o pid=,ppid=,args= -p $p; p=$(ps -o ppid= -p $p | tr -d ' '); done`):
  the host owns your terminal, so restarting the host ends you.
- **Count the host's panes before a cutover.** Walk `/proc` for pane shells by parent, children
  of the host against children of the window, and check the window holds no pseudoterminals.
  Collect every agent's resume line from `list_panes` first and diff it afterwards: a pane count
  says nothing about whether a session was re-rolled.
- **The installed binary is a branch, not a version.** Agents install their own branches over one
  symlink, so a feature can vanish from Parker's screen because someone installed a branch that
  never had it. Before believing "it's gone", check
  `git merge-base --is-ancestor <feature sha> <the launcher's sha>`, and say what a swap to
  main would drop before making it.
- **Wait for the build, then verify by content.** Copying an artifact while cargo is still
  compiling ships the previous binary under the new commit's name, and "Finished" prints for a
  no-op too. Wait for the build to exit, then hash the new binary against the one it replaces
  (two commits producing identical bytes is the tell), and probe for a literal the change alone
  introduces: it must be absent from the binary being replaced, or it proves nothing.
- **"Did my change land?" is three questions: merged, built, running.** Merged:
  `gh pr view <n> --json state,mergedAt`. Built: `git grep -c '<symbol>' <built sha> -- app/src`,
  the source at the commit the build came from, which is the load-bearing check (a `const`, a
  test-only item or an inlined function leaves no string in a release binary). Running:
  `ls -l /proc/<window pid>/exe`, and for the host your own pane's parent
  (`ps -o ppid= -p $$`), which can be older than the launcher. The launcher can move between
  your check and the person's restart, so re-read it each time you say "restart and it's in".

## The gpui checkout and the patch stack

- **gpui comes from a sibling checkout, and the shared one drifts.** Cargo resolves gpui at
  `<worktree>/../zed-upstream` (`app/Cargo.toml`, pinned by `zed_rev`), so every worktree
  under `.worktrees/` or `~/Work/` builds against one shared `~/Work/zed-upstream`, and a
  lab directory such as `~/Work/td-consolidate-lab/` has its own. `scripts/prepare-gpui.sh`
  applies `docs/patches/` in order and skips patches already present. A build that fails
  with E0425 or E0599 on a renderer symbol (`set_crt_rects_tubes_glow`,
  `desktop_cutout`, `set_crt_rects_tubes_blur`) means the zed checkout is stale, not that
  the code is broken: run `ZED_UPSTREAM_DIR=<that checkout> bash scripts/prepare-gpui.sh`
  after `git apply --check` passes and no cargo is building there.
- **A renderer patch, or any build that needs patches the shared checkout lacks, builds in a
  private pair.** Make a container directory; `git worktree add <C>/terminal-delight` for
  TD and `git -C ~/Work/zed-upstream worktree add --detach <C>/zed-upstream <zed_rev>`;
  run `ZED_UPSTREAM_DIR=<C>/zed-upstream bash scripts/prepare-gpui.sh` from the TD tree.
  Never edit shaders in the shared checkout: it puts unmerged work into every agent's next
  build. A worktree made elsewhere can be `git worktree move`d into the container.
- **A new patch must apply to the shared checkout too.** Its files have drifted (someone ran
  rustfmt over `gpui_wgpu.rs` re-exports), so a patch with three lines of context can apply
  on a clean stack and not on the shared one, and `prepare-gpui.sh` then stops everyone's
  build. Check `git -C ~/Work/zed-upstream apply --check <patch>` before merging, and after
  merging a change whose TD side calls a new renderer symbol, apply it to the shared
  checkout yourself. Regenerate a patch against a clean baseline (`git show HEAD:<file>`
  plus the earlier patches, including every file they touch).
- **WGSL compiles at runtime.** `cargo build` passing proves nothing about a shader; launch a
  hidden window and look.

## The wave follower

- **The follower's branch comes from a systemd drop-in.** `td-wave-follow` (on
  `td-wave-follow.timer`, every five minutes) reads `TD_WAVE_BRANCH` from
  `~/.config/systemd/user/td-wave-follow.service.d/branch.conf`; the script's own default
  is older, so a hand run needs the variable set. It builds the head in
  `~/Work/td-consolidate-lab`, runs the tests, installs `td-<sha8>-wave`, and swaps the
  window only when `desk-reserve status` says away (or `--now`) and the wire and core match
  the running window. State is `~/.local/state/terminal-delight/wave-follow.json`, logs
  under `~/.cache/td-wave-follow/`. When the integration branch moves to a new version,
  update the drop-in. `refused-not-on-branch … left alone` in `wave-follow.json` means it
  still names an older branch (or the launcher runs a local preview): set `TD_WAVE_BRANCH`
  there, then `systemctl --user daemon-reload`. `waiting-held` means the host still holds
  panes the window has closed; the follower looks again on each tick. The landing rule itself is in `RELEASING.md` (Waves on the
  development branch).
