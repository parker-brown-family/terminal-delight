# Vendored usage collectors

The four collectors beside this file are copies of Omarchy's agent usage
collectors, compiled into the terminal-delight binary by
[`crate::usage`](../usage.rs) and written back out to
`~/.cache/terminal-delight/agent-usage/` to be run.

| File | Upstream | Taken from | Edited here |
|---|---|---|---|
| `omarchy-agent-usage-claude` | `omarchy/bin/omarchy-agent-usage-claude` | package `4.0.1-1`, 2026-09-02 | no |
| `omarchy-agent-usage-codex` | `omarchy/bin/omarchy-agent-usage-codex` | `quattro` at `4cd8a08` (`v4.0.2`), 2026-09-15 | yes, see below |
| `omarchy-agent-usage-fireworks` | `omarchy/bin/omarchy-agent-usage-fireworks` | package `4.0.1-1`, 2026-09-02 | no |
| `omarchy-agent-usage-grok` | `omarchy/bin/omarchy-agent-usage-grok` | upstream, unedited (#934) | no |

- **Source:** <https://github.com/basecamp/omarchy>, MIT.

Worth re-checking whenever an agent vendor ships a CLI change: these collectors
shell out to the agent's own binary, so an argument upstream has already renamed
goes on failing quietly here until the collector learns it.

## Why they were byte-identical, and why that ended

They were copied without a single edit so that a `cmp` against an installed
Omarchy was the entire audit and a re-sync was a `cp`. That plan stopped working
upstream: by Omarchy `4.6.1` every one of these collectors imports a shared
module, `shell/plugins/agents/collectors.py` (about 3,900 lines), from
`$OMARCHY_PATH`, and none runs on its own any more. A plain `cp` of a current
upstream collector would fail on a machine without Omarchy. Issue #1402
("vendored usage collectors have drifted from Omarchy") holds the choice between
vendoring that module too and owning the collectors outright.

Until that is settled, a fix upstream has made is ported by hand, as a marked
edit, rather than by copying the file:

- **`omarchy-agent-usage-codex`** reads every bucket in the app-server's
  `rateLimitsByLimitId` rather than only `rateLimits` (a model's own allowance,
  such as an "Astra" limit, becomes its own limits, labelled
  "Astra Session (5-hour)", "Astra Weekly (7-day)"), and publishes the free
  full resets the account holds as `resetCredits: {available, nextExpiresAt}`.
  Ported from upstream `4.6.1`'s `limit_window`, `window_title`,
  `rate_limit_buckets`, `bucket_limits` and `reset_credits` (issue #1543). Two
  differences from upstream: a scoped limit's `label` carries its model's name
  and its span, because Terminal Delight shows a limit by its label and reads
  its length from the span; and a reply that lists credits with none available
  publishes `available: 0` where upstream omits the field, because that zero
  is known. A reply without the field still omits it.

The visible consequence of the copies keeping upstream's paths is that a
collector run uses them even on a machine with no Omarchy on it:

- `~/.cache/omarchy/agent-usage/` — the collectors' own cache.
- `~/.config/omarchy/agents/fireworks.json` — where the Fireworks collector reads
  a configured funding figure, if you want a balance rather than just tokens.

That is a directory name, not a dependency. Nothing in these copies calls
Omarchy, Hyprland, or a bar: they are Python 3 **stdlib only**, and they read the
agent's own files and ask the vendor for the authoritative limits. See
`docs/features/04-plugins.md` for the full argument.

## Checking for drift

```
cmp app/src/vendor/omarchy-agent-usage-claude /usr/share/omarchy/bin/omarchy-agent-usage-claude
```

A difference is now expected for every file. Read the upstream diff for fixes
to the parts that talk to a vendor (an app-server method, an endpoint, a
response field), port what applies, run `cargo test usage::`, and record the
edit in the table above. The record contract is the thing to watch:
`crate::usage::Record::from_json` parses what these print, and a field that
changes name upstream goes quiet here rather than loud.

## Where the records go

The runner writes each collector's stdout to
`${XDG_STATE_HOME:-~/.local/state}/terminal-delight/agents/usage/<id>.json` —
TD's own directory, never Omarchy's. On a machine with both, Omarchy keeps
writing its directory on the bar widget's timer, TD writes this one, and
`usage::read_all` resolves the overlap by whichever record is newer.
