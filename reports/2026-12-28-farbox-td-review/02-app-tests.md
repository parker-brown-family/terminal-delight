# Rust test review: `app/tests/`

Reviewed at `origin/main` f1b4b22f. `app/tests/` holds 12 Rust test files (5,050 lines). The rest are fixtures: vendored decision-brief cases, `.mjs` harness, jsonl and html files. Every `.rs` file was read in full. `app/src/` was consulted only where a test makes a claim about it. Nothing was built.

Finding 1 was confirmed by hand. The rest were checked against the code but not run.

## Findings, most severe first

1. **High: `app/tests/absent_values.rs:130`.** The scan cuts each source file at the first `"#[cfg(test)]\nmod tests"`, and that also matches `#[cfg(test)]\nmod testsync;` at `src/main.rs:158-159`. As a result, about 56,900 of `main.rs`'s 57,040 lines are never scanned. Two live violations of exactly the guarded shape sit at `src/main.rs:2846-2847` (`and_then(Value::as_u64).unwrap_or(0)` and its `as_f64`/`0.0` twin), and the test stays green. **Fix:** match a column-0 `#[cfg(test)]` followed by `mod <ident> {`, the way `build.rs::normalise` does. Add a matcher case for `mod testsync;`, then fix the two sites.
2. **High: `app/tests/bench_adversarial.rs:250-281` (the whole file).** The file claims to stress the parser, but `surface -` never parses TDSP. `surfacefeed::run_cli` (`src/surfacefeed.rs:837-896`) only runs `serde_json::from_str` and drops the raw value to disk. No test in the file can fail on a parser bug. The `surface --check` named in the header does not exist. `a_duplicate_register_key_does_not_merge_two_bodies` (`:470-481`) uses two different keys and asserts on a file path. **Fix:** drive `surface::parse` / `parse_lenient` (`src/surface.rs:2061`, `:2132`) and assert on the parsed `Post`.
3. **Medium: `app/tests/workbench_surface.rs:288-301`.** "Nothing to say is refused" only asserts `!ok`, but every `ctl` call targets `--pid 4294967295`, so any send fails anyway. **Fix:** assert that the error is a usage error and does not contain `NO_SUCH_WINDOW`.
4. **Medium: `app/tests/host_socket.rs:51-63`, `:598-607`.** The test hosts get no `XDG_STATE_HOME` or `HOME`, so `diag::route_stderr` (`src/host.rs:2012`) appends to the real `~/.local/state/terminal-delight/logs/`. `host-takeover.log`, `host-clash.log` and others are already there, and a host panic would file a real crash record. **Fix:** point `XDG_STATE_HOME` and `HOME` under `runtime`, and print that log when a test fails.
5. **Medium: `app/tests/restricted.rs:112-152`, `:344-363`, `:473-502`.** Sandboxed children are killed only on the happy path, and `Child` does not kill on drop. A failed assert leaks a polling python loop, or a supervisor plus a setsid'd grandchild writing every 20 ms. **Fix:** a kill-on-drop guard that kills the process group.
6. **Medium: `app/tests/host_socket.rs:257-260`.** "Pane survives its window" is checked the instant the stream drops, before the host has handled the EOF, so it can't catch a kill-on-disconnect regression. **Fix:** wait, then assert.
7. **Medium: `app/tests/workbench_surface.rs:177-180`, `:194-197`.** Two assertions cannot fail. Derive output strips the "Deliverable:" prefix, so `!out.contains("Deliverable")` holds whatever is derived, and `"15868dd2f"` never appears in the input. **Fix:** assert `starts_with("nothing derivable")`.
8. **Medium: `app/tests/absent_values.rs:405-424` (matcher).** The matcher misses the direct `.as_f64().unwrap_or(0.0)` form. There is a live example at `src/docview/snapshot.rs:1411-1413` (`scroll_y`). **Fix:** extend the matcher and review the new hits.
9. **Low: `dispatch_cli.rs:134-156`, `broken_pipe.rs:125-138`, `:257-270`.** `XDG_CACHE_HOME` is not isolated even though TD reads it (`src/docview/cache.rs:39`, `src/usage.rs:410`). The same env block is copied three times, and one copy misses `env_remove("TD_SESSION")`. **Fix:** one shared helper.
10. **Low: `app/tests/workbench_surface.rs:11-13`.** The doc promises a timeout, but `surface()` and `ctl()` have none, so a regression hangs the binary. **Fix:** reuse `dispatch_cli.rs`'s `wait_or_kill`.
11. **Low: `app/tests/snapshot_engine.rs`.** Several assertions depend on wall-clock time and can flake under load:
    - `:1913` `<2s`
    - `:1703` `<5s`
    - `:943` `<10s`
    - `:1047` and `:1069` count connections after a fixed 1500 ms sleep.

    **Fix:** poll until the condition holds, with a generous deadline.
12. **Low: `app/tests/reading_record.rs:20-42`, `:55-58`.** `checkpoint_worker` is a `#[test]` that returns immediately unless an env var nothing sets is present. The drift comparison uses a hard-coded `/home/parker/BROWN-FAMILY-SPORTS/...` path that is absent here, so it is silently skipped.
13. **Low: `bench_adversarial.rs:257`, `workbench_surface.rs:31`.** The `/tmp/td-adv-<pid>` and `/tmp/td-wbs-<pid>` scratch directories are never removed, even though a `Scratch` guard already exists.
14. **Low: `app/tests/snapshot_engine.rs`.**
    - `:589`: `let _ =` on `dialog(...)` hides a skipped leg.
    - `:1116-1118`: the comment says "unchanged" but the code only checks `is_ok()`.
    - `:680`: `u32` subtraction can underflow.
15. **Low (source bug): `app/build.rs:140`.** `read_to_string(f).unwrap_or_default()` silently hashes a moved `PROTO_FILES` entry as empty, so the wire fingerprint stops covering it. **Fix:** panic, or emit `cargo:warning`.

## Nits

- **`uninstall_cli.rs:36`:** `combined.contains(args[0])` holds for almost any output.
- **`host_socket.rs:316`:** `msg.contains('1')` holds for almost any message.
- **`bench_adversarial.rs:292-296`:** checking exit code 101 would be sturdier than grepping for "panicked".
- **`snapshot_engine.rs:140-145`:** `running(pid)` can be fooled by pid reuse.
- **`snapshot_engine.rs:1038-1042`:** the scratch directory leaks on the skip path.
- **`restricted.rs:22-28`:** shells out to `python3` for the home directory; `getpwuid` would avoid that.

## Overall

The suite is unusually self-aware: many tests document how they were once vacuous and add positive controls. The two worst problems sit next to that work. The absent-values guard can't see `main.rs`, and the adversarial file never reaches the parser. Isolation is the recurring weak spot: logs, cache, `/tmp` and live processes leak out of tests. One throwaway-home helper and one kill-on-drop helper would close most of the medium and low items.
