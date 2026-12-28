#!/usr/bin/env bash
# Check one TLA+ model, every rule on its own, against what is expected.
#
#   verify/check.sh verify/rest-sleep/RestSleep.tla [CONFIG.cfg]
#
# Checked with TLC 1.7.4 (pinned: mise http:tla2tools@1.7.4, or
# TLA2TOOLS=/path/to/tla2tools.jar), one worker. A config none of whose rules
# is a listed finding is first checked in one run with all its rules; only if
# that run does not hold is each INVARIANT checked by itself, so the result
# still names every rule. A config with a listed finding is checked one rule
# at a run from the start, since TLC stops at the first rule that breaks.
# The model's folder may hold `findings.txt`: one rule per line that the code
# as it stands is KNOWN to break. The result per rule is one of
#   holds             as promised
#   breaks (finding)  a known finding, listed in findings.txt
#   BREAKS            a new break: a bug in the code, or the model drifted
#   FIXED?            listed as a finding but now holds: drop it from the list
# Exit status 1 when anything reads BREAKS or FIXED?, 0 otherwise, and 2 when
# there is nothing to check: no such file, or a config that names no rule.
set -uo pipefail
spec=${1:?usage: verify/check.sh SPEC.tla [CONFIG.cfg]}
dir=$(cd "$(dirname "$spec")" && pwd) || exit 2
name=$(basename "$spec" .tla)
cfg=${2:-$dir/$name.cfg}
for file in "$dir/$name.tla" "$cfg"; do
  [ -f "$file" ] || { echo "verify/check.sh: no such file: $file" >&2; exit 2; }
done
jar=${TLA2TOOLS:-}
if [ -z "$jar" ]; then
  jar="$(mise where http:tla2tools@1.7.4 2>/dev/null)/tla2tools.jar"
fi
[ -f "$jar" ] || { echo "no tla2tools.jar: mise install 'http:tla2tools[url=https://github.com/tlaplus/tlaplus/releases/download/v1.7.4/tla2tools.jar]@1.7.4', or set TLA2TOOLS" >&2; exit 2; }
java=${JAVA:-java}
# A config of its own may keep its own list: findings-<config>.txt.
findings="$dir/findings-$(basename "$cfg" .cfg).txt"
[ -f "$findings" ] || findings="$dir/findings.txt"
[ -f "$findings" ] || findings=/dev/null
work=$(mktemp -d "${TMPDIR:-/tmp}/verify.XXXXXX")
trap 'rm -rf "$work"' EXIT
cp "$dir"/*.tla "$work"/
base=$(grep -vE '^\s*INVARIANT' "$cfg")
rules=$(grep -E '^\s*INVARIANT' "$cfg" | awk '{for (i = 2; i <= NF; i++) print $i}')
[ -n "$rules" ] || { echo "verify/check.sh: $cfg names no INVARIANT, so nothing would be checked" >&2; exit 2; }
bad=0
tlc() {
  (cd "$work" && "$java" -XX:+UseParallelGC -cp "$jar" tlc2.TLC -workers 1 -deadlock \
     -config "$1" "$name.tla" 2>&1)
}
printf '%s (%s)\n' "$name" "$(basename "$cfg")"
# One run for every rule, when none is expected to break.
listed=no
for rule in $rules; do grep -qx "$rule" "$findings" && listed=yes; done
if [ "$listed" = no ]; then
  printf '%s\n' "$base" > "$work/all.cfg"
  for rule in $rules; do printf 'INVARIANT %s\n' "$rule" >> "$work/all.cfg"; done
  if grep -q "Model checking completed. No error has been found" <<<"$(tlc all.cfg)"; then
    for rule in $rules; do printf '  %-28s %s\n' "$rule" holds; done
    exit 0
  fi
fi
for rule in $rules; do
  printf '%s\nINVARIANT %s\n' "$base" "$rule" > "$work/one.cfg"
  out=$(tlc one.cfg)
  known=$(grep -qx "$rule" "$findings" && echo yes || echo no)
  if grep -q "Invariant $rule is violated" <<<"$out"; then
    if [ "$known" = yes ]; then res="breaks (finding)"; else res="BREAKS"; bad=1; fi
  elif grep -q "Model checking completed. No error has been found" <<<"$out"; then
    if [ "$known" = yes ]; then res="FIXED?"; bad=1; else res="holds"; fi
  else
    res="ERROR"; bad=1
    printf '%s\n' "$out" | tail -5 >&2
  fi
  printf '  %-28s %s\n' "$rule" "$res"
done
exit $bad
