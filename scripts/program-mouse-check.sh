#!/usr/bin/env bash
# Press a REAL mouse on a program that asked for it, and ask the program what
# it heard. tmux with `mouse on`, two panes side by side: a click must pick the
# pane under it, a drag must move the line between them, and the wheel must
# scroll the pane the pointer is over, not the one clicked last. With Shift
# held, tmux must hear nothing and the window must select.
#
# The window is on a display of its own (scripts/lib/private-display.sh), and
# tmux on a server of its own.
#
# Usage:  scripts/program-mouse-check.sh [path-to-terminal-delight]
# Exit 0: every step held. 1: one did not. 2: something it needs is missing.
set -uo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
. "$ROOT/scripts/lib/private-display.sh"

BIN="${1:-$ROOT/app/target/release/terminal-delight}"
[ -x "$BIN" ] || { echo "no binary at $BIN" >&2; exit 2; }
for need in tmux magick xdotool; do
  command -v "$need" >/dev/null || { echo "needs $need" >&2; exit 2; }
done
BIN=$(readlink -f "$BIN")
OUT="${OUT:-${TMPDIR:-/tmp}/td-program-mouse-$$}"
RIG=$(mktemp -d)
mkdir -p "$OUT"
unset TMUX
trap 'tmux -S "$RIG/tmux" kill-server 2>/dev/null; private_end "$RIG"' EXIT
private_display
private_homes "$RIG"
export TD_SESSION="mouse-$$" TD_MCP_SCRIPTED=1

cat > "$RIG/tmux.conf" <<'CONF'
set -g mouse on
set -g status off
set -g default-command "seq 200; exec cat"
CONF

fail=0
ok() { echo "   ok   $1"; }
bad() { echo "   FAIL $1"; fail=1; }
of() { tmux -S "$RIG/tmux" display -p -t "$1" "$2" 2>/dev/null; }
active() { of : '#{pane_index}'; }
at() { xdotool mousemove "$1" "$2"; sleep 0.2; }
# is <what it means> <what it must be> <command …>: within five seconds
is() {
  local means=$1 want=$2 got; shift 2
  for _ in $(seq 1 25); do got=$("$@"); [ "$got" = "$want" ] && { ok "$means"; return; }; sleep 0.2; done
  bad "$means: wanted $want, got $got"
}

"$BIN" > "$RIG/window.log" 2>&1 &
WIN=$!
private_window "$WIN" || { echo "the window never appeared:" >&2; tail -25 "$RIG/window.log" >&2; exit 1; }
said=$("$BIN" ctl --pid "$WIN" adopt --cwd "$RIG" --run "tmux -S $RIG/tmux -f $RIG/tmux.conf new-session \\; split-window -h" 2>&1)
for _ in $(seq 1 100); do [ "$(of :.1 '#{pane_index}')" = 1 ] && break; sleep 0.2; done
[ "$(of :.1 '#{pane_index}')" = 1 ] || { private_shot "$OUT/opened.png"; echo "tmux never started; adopt said: $said; see $OUT/opened.png" >&2; exit 1; }
sleep 3
private_shot "$OUT/opened.png" || { echo "nothing was drawn" >&2; exit 1; }

# The two halves of the grid. Wherever the left bar ends, these are in them.
LEFT=500 RIGHT=1150 Y=450
at $LEFT $Y; xdotool click 1
is "a click picks the pane on the left" 0 active
at $RIGHT $Y; xdotool click 1
is "a click picks the pane on the right" 1 active

at $LEFT $Y; xdotool click 4
is "the wheel scrolls the pane under the pointer" 1 of :.0 '#{pane_in_mode}'
is "and not the one clicked last" 0 of :.1 '#{pane_in_mode}'

# The line between the panes is one column wide and in the middle of the grid,
# give or take the left bar: press along it in steps narrower than a column.
width=$(of :.0 '#{pane_width}') whole=$(of :.0 '#{window_width}')
echo "   the left pane is $width of $whole columns"
line=""
for x in $(seq 740 5 880); do
  at "$x" $Y; xdotool mousedown 1; at $((x + 45)) $Y; at $((x + 90)) $Y; xdotool mouseup 1; sleep 0.2
  [ "$(of :.0 '#{pane_width}')" -gt "$width" ] && { line=$x; break; }
done
[ -n "$line" ] && ok "a drag moves the line between them, to $(of :.0 '#{pane_width}') columns" || bad "no drag moved the line between the panes"

at $RIGHT $Y; xdotool click 1
is "the right pane is picked again" 1 active
private_shot "$OUT/before-shift.png"
at $LEFT $Y; xdotool keydown shift mousedown 1; at $((LEFT + 60)) $((Y + 60)); xdotool mouseup 1 keyup shift
sleep 1.5
is "with Shift held tmux hears nothing" 1 active
private_shot "$OUT/shift.png"
lit=$(magick "$OUT/before-shift.png" "$OUT/shift.png" -crop "400x200+$((LEFT - 200))+$((Y - 60))" +repage -compose difference -composite -colorspace Gray -threshold 8% -format '%[fx:int(mean*w*h)]' info:)
[ "${lit:-0}" -gt 400 ] && ok "and the window selects: $lit pixels lit" || bad "Shift and a drag selected nothing ($lit pixels)"

echo "pictures in $OUT"
[ "$fail" -eq 0 ] && echo "every step held" || echo "a step did not"
exit "$fail"
