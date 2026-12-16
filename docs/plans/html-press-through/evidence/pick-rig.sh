#!/usr/bin/env bash
# Time a press and a hover in a real, hidden Terminal Delight window, through
# `ctl doc press|hover|page`. Nothing appears on screen; the window and its
# host go when the run ends.
#   perf-rig.sh <terminal-delight binary> [out dir]
set -uo pipefail
ROOT=$(cd "$(dirname "$0")/../../../.." && pwd)
TD=$(readlink -f "$1"); OUT=${2:-$HOME/.cache/td-press-perf}; mkdir -p "$OUT"
# shellcheck source=../../../../scripts/lib/hidden-window.sh
. "$ROOT/scripts/lib/hidden-window.sh"
trap hidden_cleanup EXIT
SESSION=presspk-$$; LOG=$OUT/window-$$.log
cat > "$OUT/launch-$$.sh" <<L
exec env -u CLAUDE_CODE_CHILD_SESSION -u CLAUDE_CODE_SESSION_ID -u CLAUDECODE -u CLAUDE_CODE_ENTRYPOINT -u CLAUDE_CODE_SSE_PORT -u TD_PANE_ID -u TD_TAG TD_MCP_SCRIPTED=1 TD_SESSION=$SESSION $TD > $LOG 2>&1
L
hidden_launch "$SESSION" "special:presspk" "$LOG" "sh $OUT/launch-$$.sh"
echo "window $WIN on special:presspk, $("$TD" --build-info)"
python3 -I "$(dirname "$0")/pick-drive.py" "$TD" "$WIN" "$HOME/.cache/td-press-perf/pick/playground-copy.html"
