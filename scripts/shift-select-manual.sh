#!/usr/bin/env bash
# Press shift+arrow at a REAL composer and measure the highlight.
#
# The composer only draws on an AGENT pane (`shows.composer = is_agent`), so
# this opens one: a copy of bash NAMED `claude`, run by absolute path, because
# the host decides a pane is an agent from the process name, and `claude` on
# PATH would start a person's real one.
#
# THE WINDOW IS ON A DISPLAY OF ITS OWN (scripts/lib/private-display.sh), and
# the keys are pressed there. It used to open on the real screen and type into
# whatever had the focus, checking before each key that this was its own window.
#
# Each step's highlight is read off its picture: how wide the part is that
# differs from the draft with nothing selected. Six letters are half as wide
# again as four; a caret alone is a few pixels.
#
# Usage:  scripts/shift-select-manual.sh [path-to-terminal-delight]
# Exit 0: every step held. 1: one did not. 2: something it needs is missing.
set -uo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
. "$ROOT/scripts/lib/private-display.sh"

BIN="${1:-$ROOT/app/target/release/terminal-delight}"
[ -x "$BIN" ] || { echo "no binary at $BIN" >&2; exit 2; }
command -v magick >/dev/null || { echo "needs ImageMagick" >&2; exit 2; }
BIN=$(readlink -f "$BIN")
BAND="90+0+760" # the composer's line, in a window 900 tall
OUT="${OUT:-${TMPDIR:-/tmp}/td-shift-select-$$}"
RIG=$(mktemp -d)
mkdir -p "$OUT"
trap 'private_end "$RIG"' EXIT
private_display
private_homes "$RIG"
export TD_SESSION="shiftsel-$$" TD_MCP_SCRIPTED=1

cp "$(readlink -f "$(command -v bash)")" "$RIG/claude"
cat > "$RIG/agent.sh" <<'AGENT'
printf '\033[?1049hstand-in agent. the composer below is the thing under test.\r\n'
while IFS= read -r _line; do printf 'heard it\r\n'; done
AGENT

fail=0
ok() { echo "   ok   $1"; }
bad() { echo "   FAIL $1"; fail=1; }
ctl() { "$BIN" ctl --pid "$WIN" "$@" 2>&1 | head -1; }
keys() { for k in "$@"; do xdotool key --clearmodifiers "$k"; sleep 0.1; done; }
shot() { sleep 1.5; private_shot "$OUT/$1.png" || bad "could not photograph $1"; }
# width <shot>: of what differs from the draft with nothing selected, in pixels
width() {
  magick "$OUT/draft.png" "$OUT/$1.png" -crop "x$BAND" +repage -compose difference -composite \
    -colorspace Gray -threshold 8% -format '%@' info: 2>/dev/null | sed 's/x.*//'
}

# written <shot>: how wide the bright writing on the composer's line is
written() { magick "$OUT/$1.png" -crop "700x60+290+760" +repage -colorspace Gray -threshold 45% -format '%@' info: 2>/dev/null | sed 's/x.*//'; }

"$BIN" > "$RIG/window.log" 2>&1 &
WIN=$!
private_window "$WIN" || { echo "the window never appeared; the last of its log:" >&2; tail -25 "$RIG/window.log" >&2; exit 1; }
private_shot "$OUT/opened.png" || { echo "nothing was drawn" >&2; exit 1; }
ctl adopt --cwd "$RIG" --run "$RIG/claude $RIG/agent.sh"
for _ in $(seq 1 60); do private_pid claude >/dev/null && break; sleep 0.25; done
private_pid claude >/dev/null || { echo "the stand-in never started; see $OUT/opened.png" >&2; exit 1; }
sleep 3
xdotool mousemove 700 400 click 1   # the pane, so the keys are its own
keys alt+k
shot bench
xdotool type --delay 40 "alpha beta gamma"
shot draft
FOUR="" SIX=""
# THE GUARD THIS RIG EXISTS FOR. A first run photographed six identical frames
# of a SHELL pane with no composer on it and reported success, because nothing
# asserted the keystrokes had landed anywhere.
[ "$(width bench)" -gt 60 ] 2>/dev/null && ok "the draft is on the screen" || bad "the draft changed nothing on screen: there is no composer here"

keys shift+Left shift+Left shift+Left shift+Left
shot four
FOUR=$(width four)
[ "${FOUR:-0}" -gt 20 ] && ok "shift+Left four times lights a run $FOUR px wide" || bad "four shift+Lefts lit ${FOUR:-nothing} px"
keys shift+Left shift+Left
shot six
SIX=$(width six)
[ $(( ${SIX:-0} * 10 )) -gt $(( ${FOUR:-0} * 13 )) ] && ok "two more and the anchor holds: $SIX px" || bad "six shift+Lefts lit ${SIX:-nothing} px, four lit ${FOUR:-nothing}"
keys Left
shot collapsed
# The caret is drawn where the selection began, and gone from the end of the
# line: two thin marks, and nothing lit between them.
magick "$OUT/collapsed.png" "$OUT/six.png" -crop "x$BAND" +repage -compose difference -composite -colorspace Gray -threshold 8% \
  -format '%@' info: | sed 's/x.*//' | { read -r lit; [ "${lit:-0}" -gt 20 ]; } &&
  ok "a plain Left puts the highlight out" || bad "a plain Left left the highlight lit"
keys ctrl+a
shot all
ALL=$(width all)
[ "${ALL:-0}" -gt $(( ${SIX:-0} * 2 )) ] && ok "ctrl+a lights the whole draft: $ALL px" || bad "ctrl+a lit ${ALL:-nothing} px"
xdotool type "X"
shot over
[ "$(written over)" -lt $(( $(written draft) / 3 )) ] && ok "one letter replaces everything: $(written over) px of writing, from $(written draft)" ||
  bad "typing over the selection left $(written over) px of writing"

echo "pictures in $OUT"
[ "$fail" -eq 0 ] && echo "every step held" || echo "a step did not"
exit "$fail"
