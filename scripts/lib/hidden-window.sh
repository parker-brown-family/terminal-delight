# shellcheck shell=bash
# A real terminal-delight window nobody can see, for the scripts that drive
# one through its control socket: scripts/doc-float-soak.sh,
# doc-split-check.sh, doc-notes-check.sh and doc-page-soak.sh. Sourced, never
# run. The caller sets $TD, the binary, before it launches anything.
#
# THE WINDOW IS HIDDEN. Hyprland launches it onto a special workspace with
# `render_unfocused` and `no_initial_focus`, so nothing appears on screen, no
# tile is resized and focus never moves. If it lands anywhere but that
# workspace it is killed at once and the run exits 4, without retrying.
#
# A script that needs nothing from Hyprland or the graphics card calls
# hidden_private first, and then its windows are not on the desktop at all.
# What measures memory or the card, or photographs with grim, cannot.
#
#   hidden_private <dir>
#       Put every window of this run on a display of its own
#       (lib/private-display.sh), with settings and records of its own under
#       <dir>. hidden_launch then takes its <workspace> and does not use it.
#       Exits 2 when this machine has no Xvfb or no software Vulkan driver.
#   hidden_launch <session> <workspace> <log> <command>
#       Launch <command> — a shell command line Hyprland runs, which must set
#       TD_SESSION=<session>, exec $TD and write its output to <log> — on
#       <workspace>, a `special:` name. Waits for the window titled for that
#       session, checks where it landed, and waits until its control socket
#       answers. Sets WIN to its pid. Exits 1 if no window appears or Hyprland
#       refuses the launch, 4 if it is not hidden. <command> may not contain
#       a double quote: it travels inside a Lua string.
#   stand_in_agent <dir>
#       Write <dir>/bin/claude, a program that a pane takes for an agent: it asks
#       for bracketed paste and writes down in <dir>/typed.bin whatever arrives.
#   as_agent <args…>
#       `ctl <args…>`, called by that stand-in once it is running in a pane. The
#       window and its host read who is calling from the process tree, so a call
#       this script makes itself is nobody's.
#   ctl_again <args…>
#       `ctl <args…>`, asked again while the window has not answered. A first page
#       starts a browser, and that can take longer than the window's own two
#       seconds. For requests that change nothing the second time.
#   hidden_close
#       Close the window in WIN, wait for it to exit, and forget it. Its
#       session host keeps running, as it would for a person closing it.
#   ctl <args…>
#       `terminal-delight ctl` against WIN, the first line of the answer with
#       the answering window's pid taken off.
#   hidden_cleanup
#       Everything the run made goes with it: hidden_stop, then hidden_sweep.
#       Scripts with more of their own to tidy call the two halves around it.
#   hidden_stop
#       Kill every window still open and every session's `serve --session`
#       host, by pid, and wait for them to exit.
#   hidden_sweep
#       Remove each session's files — sessions/<session>.* and the backups
#       directory every layout save rotates into, sessions/backups/<session>/
#       — and the browser profile each window left in $XDG_RUNTIME_DIR. Those
#       are written as the processes exit, which is why they are swept only
#       once hidden_stop has seen both go.

WIN=""
HIDDEN_WINDOWS=""
HIDDEN_SESSIONS=""
HIDDEN_SESSION_DIR="$HOME/.config/terminal-delight/sessions"

# The client prefixes each reply with the answering window's pid and a tab.
# On a display of its own a frame is drawn in software and can take longer than
# the client waits, so there the window is asked directly, with more patience.
HIDDEN_ASK=""
ctl() {
  if [ -n "$HIDDEN_ASK" ]; then "$HIDDEN_ASK" "$WIN" "$@" 2>&1; return; fi
  "$TD" ctl --pid "$WIN" "$@" 2>&1 | head -1 | sed 's/^[0-9]*\t//'
}

ctl_again() {
  local got
  for _ in 1 2 3 4 5 6; do
    got=$(ctl "$@")
    case $got in "err the window did not answer"*|"err busy"*) sleep 1 ;; *) break ;; esac
  done
  printf '%s\n' "$got"
}

stand_in_agent() {
  STAND_IN_ASKS="$1/asks"
  mkdir -p "$1/bin" "$STAND_IN_ASKS"
  : > "$1/typed.bin"
  cat > "$1/bin/claude" <<EOF
#!/usr/bin/env python3
import os, subprocess, sys, threading, time, tty
asks = "$STAND_IN_ASKS"

def answer():
    while True:
        for name in sorted(n for n in os.listdir(asks) if n.endswith(".ask")):
            at = os.path.join(asks, name)
            args = open(at, "rb").read().split(bytes(1))[:-1]
            os.remove(at)
            got = subprocess.run(args, stdin=subprocess.DEVNULL, capture_output=True).stdout
            with open(at + ".part", "wb") as f:
                f.write(got)
            os.rename(at + ".part", at[:-4] + ".said")
        time.sleep(0.05)

threading.Thread(target=answer, daemon=True).start()
sys.stdout.write("\x1b[?2004hstand-in agent, bracketed paste on\r\n> ")
sys.stdout.flush()
tty.setraw(0)
with open("$1/typed.bin", "ab", buffering=0) as f:
    while True:
        b = os.read(0, 4096)
        if not b:
            break
        f.write(b)
EOF
  chmod +x "$1/bin/claude"
}

as_agent() {
  local at="$STAND_IN_ASKS/$BASHPID-$RANDOM"
  if [ -n "$HIDDEN_ASK" ]; then
    printf '%s\0' "$HIDDEN_ASK" "$WIN" "$@" > "$at.part"
  else
    printf '%s\0' "$TD" ctl --pid "$WIN" "$@" > "$at.part"
  fi
  mv "$at.part" "$at.ask"
  for _ in $(seq 1 700); do
    [ -e "$at.said" ] && { head -1 "$at.said" | sed 's/^[0-9]*\t//'; rm -f "$at.said"; return 0; }
    sleep 0.05
  done
  echo "err the stand-in did not answer"
}

hidden_private() {
  . "$(dirname "${BASH_SOURCE[0]}")/private-display.sh"
  private_display
  private_homes "$1"
  HIDDEN_SESSION_DIR="$XDG_CONFIG_HOME/terminal-delight/sessions"
  HIDDEN_ASK="$1/ask-window"
  cat > "$HIDDEN_ASK" <<'EOF'
#!/usr/bin/env python3
# ask-window <pid> <words…>: one line to that window's control socket, and its answer
import os, socket, sys
path = f"{os.environ['XDG_RUNTIME_DIR']}/terminal-delight/ctl-{sys.argv[1]}.sock"
try:
    with socket.socket(socket.AF_UNIX) as s:
        s.settimeout(30)
        s.connect(path)
        s.sendall((" ".join(sys.argv[2:]) + "\n").encode())
        print(s.makefile(encoding="utf-8").readline().rstrip("\n"))
except OSError as e:
    print(f"err no answer: {e}")
EOF
  chmod +x "$HIDDEN_ASK"
}

hidden_launch() {
  local session=$1 ws=$2 log=$3 command=$4 said landed
  # Known before the launch, so a host that comes up for a window that then
  # fails its checks is still found and stopped.
  case " $HIDDEN_SESSIONS " in *" $session "*) ;; *) HIDDEN_SESSIONS="$HIDDEN_SESSIONS $session" ;; esac
  if [ -n "${PRIVATE_XVFB:-}" ]; then
    # The command execs the window, so its pid is the window's.
    bash -c "exec $command" &
    WIN=$!
    HIDDEN_WINDOWS="$HIDDEN_WINDOWS $WIN"
    private_window "$WIN" || { echo "no window appeared — see $log"; exit 1; }
    # Its first frames are slow. It is ready once it has answered at once three
    # times in a row; closing a page that is not there needs the window itself.
    local quick=0 from
    for _ in $(seq 1 200); do
      from=$(date +%s%N)
      case $(ctl doc close) in
        "err no answer"*|"err the window did not"*) quick=0 ;;
        *) [ $(($(date +%s%N) - from)) -lt 300000000 ] && quick=$((quick + 1)) || quick=0 ;;
      esac
      [ "$quick" -ge 3 ] && return 0
      sleep 0.2
    done
    echo "the window does not answer — see $log"
    exit 1
  fi
  said=$(hyprctl dispatch "hl.dsp.exec_cmd(\"$command\", { workspace = \"$ws silent\", render_unfocused = true, no_initial_focus = true })" 2>&1)
  case "$said" in ok|"") ;; *) echo "hyprctl refused the launch: $said"; exit 1 ;; esac
  WIN=""
  for _ in $(seq 1 60); do
    WIN=$(hyprctl clients -j 2>/dev/null | jq -r --arg t "terminal-delight — $session" \
      '.[] | select(.title==$t) | .pid' | head -1)
    [ -n "$WIN" ] && break
    sleep 0.5
  done
  [ -n "$WIN" ] || { echo "no window appeared — see $log"; exit 1; }
  # Tracked before the check, so cleanup waits for it to exit either way.
  HIDDEN_WINDOWS="$HIDDEN_WINDOWS $WIN"
  landed=$(hyprctl clients -j | jq -r --argjson p "$WIN" '.[] | select(.pid==$p) | .workspace.name' | head -1)
  if [ "$landed" != "$ws" ]; then
    echo "the window landed on '$landed', not $ws — killed, nothing ran"
    kill "$WIN" 2>/dev/null
    exit 4
  fi
  for _ in $(seq 1 40); do [ "$(ctl ping)" = "pong" ] && break; sleep 0.5; done
}

hidden_close() {
  [ -n "$WIN" ] || return 0
  kill "$WIN" 2>/dev/null
  for _ in $(seq 1 50); do kill -0 "$WIN" 2>/dev/null || break; sleep 0.1; done
  # Forgotten, so cleanup never signals a pid the system may have handed on.
  # grep exits 1 when the last window is filtered out; under a caller's
  # errexit that empty result must not end the script.
  HIDDEN_WINDOWS=$(printf '%s\n' $HIDDEN_WINDOWS | { grep -vx "$WIN" || true; } | tr '\n' ' ')
  WIN=""
}

hidden_stop() {
  local pids p s alive
  pids="$HIDDEN_WINDOWS"
  # Anchored at the end of the name, so this run's docsoak12 never takes
  # another run's docsoak123 with it.
  for s in $HIDDEN_SESSIONS; do pids="$pids $(pgrep -f "serve --session $s( |\$)" 2>/dev/null)"; done
  for p in $pids; do kill "$p" 2>/dev/null; done
  for _ in $(seq 1 50); do
    alive=0
    for p in $pids; do kill -0 "$p" 2>/dev/null && alive=1; done
    [ "$alive" -eq 0 ] && break
    sleep 0.1
  done
}

hidden_sweep() {
  local s w
  for s in $HIDDEN_SESSIONS; do
    rm -f "$HIDDEN_SESSION_DIR/$s".*
    rm -rf "$HIDDEN_SESSION_DIR/backups/$s"
  done
  # A window killed outright leaves its browser's profile for the next TD to
  # sweep; these windows will not be back, so sweep their own now.
  for w in $HIDDEN_WINDOWS; do rm -rf "${XDG_RUNTIME_DIR:-/nonexistent}/terminal-delight/chromium-$w-"*; done
}

hidden_cleanup() {
  hidden_stop
  hidden_sweep
  [ -z "${PRIVATE_XVFB:-}" ] || private_end
}
