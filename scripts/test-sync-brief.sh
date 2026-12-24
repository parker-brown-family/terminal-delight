#!/usr/bin/env bash
# Prove that scripts/sync-brief-skill and scripts/sync-brief-fixtures notice
# every way TD's vendored copy can part from the skill, against a stand-in
# agent-skills repository built here. Nothing is cloned and nothing in the real
# tree is touched. CI runs this on every pull request, beside the check that the
# real copy is exactly the commit its SOURCE names.
#
# Issue #1403 sat open for six weeks while the weekly drift watch commented on
# it, because the watch never went red. Each case below is a way the copy goes
# stale or wrong; each must end in the exit code the scripts promise.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
fails=0

git_quiet() { git -C "$1" -c user.name=fixture -c user.email=fixture@example.invalid "${@:2}" >/dev/null; }

# The stand-in skill repository: every part the kit names, and a notes-format
# case, committed once.
up="$work/agent-skills"
mkdir -p "$up"
git_quiet "$up" init -q
for f in briefing/SKILL.md briefing/LICENSE briefing/README.md briefing/assets/a.js \
    briefing/reference/r.md briefing/scripts/brief.py briefing/examples/e.html \
    briefing/tests/browser.mjs decision-brief/LICENSE decision-brief/assets/notes.js \
    decision-brief/reference/layout.md decision-brief/scripts/brief-wall decision-brief/theme-rolodex.txt \
    fancy-pants-brief/LICENSE fancy-pants-brief/assets/sections.js \
    fancy-pants-brief/scripts/fancy-pants \
    decision-brief/fixtures/notes-format/README.md \
    decision-brief/fixtures/notes-format/cases/one/expected.html; do
    mkdir -p "$up/$(dirname "$f")"
    printf 'first edition of %s\n' "$f" >"$up/$f"
done
# Not part of the kit: a change here must not count as drift.
mkdir -p "$up/decision-brief"
printf 'not carried\n' >"$up/decision-brief/SKILL.md"
git_quiet "$up" add -A
git_quiet "$up" commit -q -m first

# A stand-in TD tree holding only the two scripts, since each finds its
# destination from its own location.
td="$work/td"
mkdir -p "$td/scripts" "$td/app/skills" "$td/app/tests/fixtures/decision-brief/notes-format"
cp "$here/sync-brief-skill" "$here/sync-brief-fixtures" "$td/scripts/"
kit="$td/scripts/sync-brief-skill"
fix="$td/scripts/sync-brief-fixtures"

# expect NAME WANT-EXIT WANT-TEXT -- COMMAND...
expect() {
    local name="$1" want="$2" text="$3"; shift 4
    local out code=0
    out=$("$@" 2>&1) || code=$?
    if [ "$code" -ne "$want" ]; then
        echo "FAIL $name: exit $code, wanted $want"; printf '    %s\n' "${out//$'\n'/$'\n    '}"
        fails=$((fails + 1))
    elif [ -n "$text" ] && ! grep -qF -- "$text" <<<"$out"; then
        echo "FAIL $name: output lacks '$text'"; printf '    %s\n' "${out//$'\n'/$'\n    '}"
        fails=$((fails + 1))
    else
        echo "ok   $name"
    fi
}

expect "the kit syncs from the skill's commit" 0 "synced from" -- "$kit" --from "$up" --ref HEAD
expect "the fixtures sync from the skill's commit" 0 "synced from" -- "$fix" --from "$up" --ref HEAD
expect "a fresh kit is in step with its SOURCE" 0 "in step" -- "$kit" --check --from "$up"
expect "fresh fixtures are in step with their SOURCE" 0 "in step" -- "$fix" --check --from "$up"
expect "a fresh kit is in step with the skill's main" 0 "in step" -- "$kit" --check --from "$up" --ref HEAD

# The skill moves on outside the kit: still in step.
printf 'second edition\n' >"$up/decision-brief/SKILL.md"
git_quiet "$up" commit -qam "outside the kit"
expect "a change outside the kit is not drift" 0 "in step" -- "$kit" --check --from "$up" --ref HEAD

# The skill moves on inside the kit: an edited file and a new one. This is
# #1403's shape, and the weekly watch must see it.
printf 'second edition\n' >"$up/briefing/SKILL.md"
printf 'new\n' >"$up/briefing/assets/reading.js"
git_quiet "$up" add -A
git_quiet "$up" commit -q -m "the skill moves on"
expect "an edited skill file is drift" 1 "td/briefing/SKILL.md and skill/briefing/SKILL.md differ" -- "$kit" --check --from "$up" --ref HEAD
expect "a file new in the skill is drift" 1 "Only in skill/briefing/assets: reading.js" -- "$kit" --check --from "$up" --ref HEAD
expect "the copy is still exactly the commit SOURCE names" 0 "in step" -- "$kit" --check --from "$up"

printf 'a changed case\n' >"$up/decision-brief/fixtures/notes-format/cases/one/expected.html"
git_quiet "$up" commit -qam "the format moves"
expect "a moved notes case is drift" 1 "cases/one" -- "$fix" --check --from "$up" --ref HEAD

# Hand edits to TD's copy: the copy is no longer the commit SOURCE names.
printf 'edited by hand\n' >>"$td/app/skills/fancy-pants-brief/assets/sections.js"
expect "a hand edit to the kit fails its own check" 1 "sections.js" -- "$kit" --check --from "$up"
printf 'edited by hand\n' >>"$td/app/tests/fixtures/decision-brief/notes-format/README.md"
expect "a hand edit to the fixtures fails their own check" 1 "README.md" -- "$fix" --check --from "$up"

# Syncing brings both level again.
expect "a resync brings the kit level" 0 "synced from" -- "$kit" --from "$up" --ref HEAD
expect "the resynced kit is in step with main" 0 "in step" -- "$kit" --check --from "$up" --ref HEAD
expect "a resync brings the fixtures level" 0 "synced from" -- "$fix" --from "$up" --ref HEAD
expect "the resynced fixtures are in step with main" 0 "in step" -- "$fix" --check --from "$up" --ref HEAD

# A SOURCE naming a commit the public repository does not have: a sync from a
# checkout with unpushed commits. Nobody else can check it, so it is bad input.
other="$work/unpushed"
git clone -q "$up" "$other"
printf 'local only\n' >>"$other/briefing/README.md"
git_quiet "$other" commit -qam "never pushed"
expect "a sync from unpushed work succeeds locally" 0 "synced from" -- "$kit" --from "$other" --ref HEAD
expect "but its SOURCE names a commit the skill lacks" 2 "is not a commit" -- "$kit" --check --from "$up"

if [ "$fails" -ne 0 ]; then
    echo "$fails case(s) failed"
    exit 1
fi
echo "all cases passed"
