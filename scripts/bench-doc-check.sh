#!/usr/bin/env bash
# Press the bench's document gestures the way a hand does, on an AGENT pane (a
# stand-in `claude`) with an artifact on its bench, and check what each did: a
# click on the artifact's row opens its page beside the pane, and so do Alt and a
# click, and Ctrl+Alt and a click, on the link in its text. The desktop's own
# opener is never called.
#
# The window is on a display of its own (scripts/lib/private-display.sh).
#
# Usage:  scripts/bench-doc-check.sh [path-to-terminal-delight]
# Exit 0: every step held. 1: one did not. 2: something it needs is missing.
set -uo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
. "$ROOT/scripts/lib/private-display.sh"

BIN="${1:-${TD:-$ROOT/app/target/release/terminal-delight}}"
[ -x "$BIN" ] || { echo "no binary at $BIN" >&2; exit 2; }
command -v jq >/dev/null || { echo "needs jq" >&2; exit 2; }
BIN=$(readlink -f "$BIN")
OUT=$(mktemp -d)
trap 'private_end "$OUT"' EXIT
private_display
private_homes "$OUT"
mkdir -p "$OUT/stand-in"
printf '<!doctype html><html><body><h1>Bench click</h1></body></html>\n' > "$OUT/brief.html"
cat > "$OUT/stand-in/claude" <<EOF
#!/usr/bin/env python3
import os, sys, tty
sys.stdout.write("stand-in agent\r\n> ")
sys.stdout.flush()
tty.setraw(0)
while os.read(0, 4096):
    pass
EOF
chmod +x "$OUT/stand-in/claude"
# The desktop's opener writes down that it was called, and does nothing else.
printf '#!/bin/sh\necho "$0 $*" >> "%s/opened.log"\n' "$OUT" | tee "$OUT/bin/xdg-open" > "$OUT/bin/uwsm-app"
export PATH="$OUT/stand-in:$PATH"
export TD_SESSION="bench-$$" TD_MCP_SCRIPTED=1

fail=0
ok() { echo "   ok   $1"; }
bad() { echo "   FAIL $1"; fail=1; }
# The client puts the answering window's pid and a tab before each reply.
ctl() { "$BIN" ctl --pid "$WIN" "$@" 2>&1 | head -1 | sed 's/^[0-9]*\t//'; }
panes() { ctl mcp rpc '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"list_panes","arguments":{}}}'; }
# says <what it means> <command …>: the window says ok within ten seconds. One
# drawing in software can take longer over a frame than the client waits.
says() {
  local means=$1 got; shift
  for _ in $(seq 1 20); do got=$("$@"); [[ $got == ok* ]] && { ok "$means"; return; }; sleep 0.5; done
  bad "$means: it said '$got'"
}
# opens <what it means>: within ten seconds a page is open; then it is put away.
# Asked with a question that changes nothing, because a late answer is asked again.
opens() {
  local got
  for _ in $(seq 1 20); do
    got=$(ctl doc notes)
    case $got in "err busy"*|"err no pane"*) sleep 0.5 ;; *) ok "$1"; shut; return ;; esac
  done
  bad "$1: it said '$got'"
}
shut() { for _ in $(seq 1 20); do [[ $(ctl doc close) == "err no pane"* ]] && return; sleep 0.5; done; }
# press <gesture …>: once, whatever the answer. What it did is asked after.
press() { ctl bench "$@" > /dev/null; }
# Everything the pane draws, one zone or run of text to a line.
probe() { ctl bench probe | sed 's/ \xe2\x80\x96 /\n/g' > "$OUT/probe"; }
# spot <pattern> [dx]: the middle of the first zone that matches, or dx into it
spot() {
  for _ in $(seq 1 40); do
    probe
    grep -m1 -E "$1" "$OUT/probe" | awk -v dx="${2:-}" '
      { printf "%d %d", $2 + (dx == "" ? $4 / 2 : dx), $3 + $5 / 2; found = 1 }
      END { exit !found }' && return
    sleep 0.25
  done
  return 1
}

"$BIN" > "$OUT/window.log" 2>&1 &
WIN=$!
private_window "$WIN" || { echo "the window never appeared:" >&2; tail -25 "$OUT/window.log" >&2; exit 1; }
ctl mcp on > /dev/null
ctl adopt --cwd "$OUT" --run "$OUT/stand-in/claude" > /dev/null
AGENT=""
for _ in $(seq 1 80); do
  AGENT=$(panes | jq -r '[.result.structuredContent.panes[]? | select(.mode=="CLAUDE") | .pane_id][0] // empty' 2>/dev/null)
  [ -n "$AGENT" ] && break
  sleep 0.25
done
[ -n "$AGENT" ] || { echo "the stand-in agent never showed as one: $(panes | cut -c1-400)" >&2; exit 1; }
SURF="$OUT/state/terminal-delight/surfaces/$TD_SESSION/$AGENT"
mkdir -p "$SURF"
cat > "$SURF/art.json" <<EOF
{ "td": "0.4", "kind": "artifact", "id": "art-click", "title": "Click me",
  "model": { "href": "file://$OUT/brief.html", "mime": "text/html",
             "summary": "A test artifact.", "served": "http://127.0.0.1:8611/brief.html" } }
EOF
says "the bench is turned to" ctl bench on

SHELF=$(spot 'Shelf\(Artifacts\)') && press click $SHELF
if ROW=$(spot 'OpenRow'); then
  press click $ROW
  opens "a click on the artifact's row opens its page beside the pane"
else
  bad "the artifact has no row on the bench: $(head -c 600 "$OUT/probe")"
fi
if TARGET=$(spot '^text .*file://' 30); then
  says "Alt held over the link is heard" ctl bench hover $TARGET alt
  press click $TARGET alt
  opens "Alt and a click on it open the page"
  press click $TARGET ctrl-alt
  opens "Ctrl+Alt and a click on it do too"
else
  bad "the artifact's link is not drawn: $(head -c 600 "$OUT/probe")"
fi
if [ -s "$OUT/opened.log" ]; then bad "the desktop was asked to open: $(cat "$OUT/opened.log")"; else ok "the desktop was asked to open nothing"; fi

[ "$fail" -eq 0 ] && echo "every step held" || echo "a step did not"
exit "$fail"
