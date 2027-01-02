//! Per-subscription agent usage — how much of each AI coding subscription is
//! spent, and how close it is to its ceiling.
//!
//! **TD collects nothing here.** Every number on this surface arrives as one
//! JSON record per subscription, written into a state directory by a *collector*
//! that knows how to talk to that vendor: Claude Code's transcripts plus
//! Anthropic's OAuth usage endpoint, Codex's app-server RPC, Fireworks' billing
//! API. This module reads the directory and hands the records to the panel.
//!
//! That split is the whole design, and it is why none of this requires Omarchy.
//! The record contract below is Omarchy's — its `omarchy-agent-usage-<agent>`
//! collectors publish it and its agents widget reads it — so on an Omarchy box
//! TD picks up records that are already being written and refreshed on somebody
//! else's timer, for free. On plain Ubuntu, Arch or Fedora nothing about reading
//! a directory of JSON changes; what is missing is only the writer, and a writer
//! is a plugin. Adding a subscription never touches this file either: publish a
//! record under a new `id` and the panel gains a tab.
//!
//! Two directories are searched, TD's own last, and a record present in both
//! resolves to whichever carries the newer `updatedAt`. So a machine that later
//! installs Omarchy does not end up with two stale halves of the same answer —
//! whoever collected most recently wins, regardless of who that was.

use std::path::{Path, PathBuf};

use serde_json::Value;

/// One allowance and how much of it is gone.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Limit {
    /// The vendor's own words — "Session (5-hour)", "Weekly (7-day)".
    pub label: String,
    /// Fraction used, 0.0..=1.0 as published (NOT a percentage). `None` when
    /// the collector named the window but sent no number for it: that is no
    /// reading, and reading it as 0.0 would draw the window as untouched.
    pub percent: Option<f32>,
    /// RFC3339 instant the window rolls over, or empty if the vendor didn't say.
    pub resets_at: String,
}

/// Prepaid credit, for the subscriptions that bill from a balance instead of
/// resetting a window. `estimated` is the honest half: Fireworks' real ledger
/// endpoint is permission-gated, so the number is usually funding-minus-spend
/// rather than a figure the vendor stands behind.
///
/// Each figure is `None` when the collector did not send it. A balance with no
/// `funded` has no ceiling to measure a drain against, and filling it with 0.0
/// drew money that is still there as fully spent.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Balance {
    pub remaining: Option<f64>,
    pub funded: Option<f64>,
    pub spent: Option<f64>,
    pub currency: String,
    pub estimated: bool,
}

/// Free full resets the account holds — Codex grants "Full reset (Weekly + 5
/// hr)" credits that wipe its rate limits on demand and lapse after a month.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResetCredits {
    /// How many are available now. Zero is a real answer: the vendor listed
    /// the account's credits and none is left.
    pub available: u64,
    /// RFC3339 instant the soonest-expiring available credit lapses; `None`
    /// when none is available or the vendor gave no expiry.
    pub next_expires_at: Option<String>,
}

/// One day's token total. `None` when the collector named the day and sent no
/// number for it: a gap in the week, not a day with no use.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Day {
    pub date: String,
    pub tokens: Option<u64>,
}

/// One model's token split for the reporting window. A part the collector did
/// not send is `None`: a vendor with no cache has no cache count.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelUse {
    pub model: String,
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub cache_read: Option<u64>,
    pub cache_create: Option<u64>,
}

impl ModelUse {
    /// Every token the model was billed for, cache included — the same total the
    /// day rows carry, so a model row and a day row can be compared directly.
    /// The parts that were sent, added up; `None` when none was.
    pub fn total(&self) -> Option<u64> {
        sum_known([self.input, self.output, self.cache_read, self.cache_create])
    }
}

/// The counts that were reported, added up, or `None` when none was. A count
/// nobody sent stays out of the sum rather than going in as zero.
pub fn sum_known(counts: impl IntoIterator<Item = Option<u64>>) -> Option<u64> {
    counts.into_iter().flatten().reduce(u64::saturating_add)
}

/// A count for the panel: the number, or a dash when nobody reported one.
pub fn count(n: Option<u64>) -> String {
    n.map_or_else(|| "\u{2014}".to_string(), |n| n.to_string())
}

/// One subscription's whole record.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Record {
    pub id: String,
    pub name: String,
    /// The plan the subscription runs on — "Max 20x", "Pro", "Prepaid".
    pub tier_label: String,
    /// Set when the vendor could not be reached or the sign-in has expired; it
    /// replaces the plan line rather than sitting beside it.
    pub status_text: String,
    /// What to do about `status_text` ("Run `claude auth login` …").
    pub auth_help: String,
    /// The collector's own verdict on whether this record has anything to say.
    pub ready: bool,
    /// False for collectors that can only see tokens (a billing API reports no
    /// prompt or session counts), so today's line drops those two numbers rather
    /// than printing a confident zero.
    pub has_prompt_stats: bool,
    pub limits: Vec<Limit>,
    pub balance: Option<Balance>,
    /// `None` when the collector could not say — the vendor's reply lacked the
    /// field, or the collector predates it. Unknown, never zero.
    pub reset_credits: Option<ResetCredits>,
    /// Today's and all-time counts: `None` when the collector did not send
    /// one. A vendor that renamed a field reads as unknown, not as a day with
    /// no use (issue 1671).
    pub today_prompts: Option<u64>,
    pub today_sessions: Option<u64>,
    pub today_tokens: Option<u64>,
    /// Last seven days, oldest first, today last.
    pub recent_days: Vec<Day>,
    /// Heaviest model first.
    pub models: Vec<ModelUse>,
    pub total_prompts: Option<u64>,
    pub total_sessions: Option<u64>,
    pub active_days: Option<u64>,
    /// RFC3339 instant the collector wrote this record.
    pub updated_at: String,
}

impl Record {
    /// Parse one record document. `id` is the only field a record cannot omit —
    /// it is the file's identity and the panel's tab key.
    pub fn from_json(v: &Value) -> Option<Self> {
        let s = |k: &str| {
            v.get(k)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let u = |k: &str| v.get(k).and_then(Value::as_u64);
        let b = |k: &str, dflt: bool| v.get(k).and_then(Value::as_bool).unwrap_or(dflt);
        let id = v.get("id").and_then(Value::as_str)?.to_string();
        if id.is_empty() {
            return None;
        }

        let limits = v
            .get("limits")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| {
                        let label = x
                            .get("label")
                            .or_else(|| x.get("title"))
                            .and_then(Value::as_str)?
                            .to_string();
                        Some(Limit {
                            label,
                            percent: x.get("percent").and_then(Value::as_f64).map(|p| p as f32),
                            resets_at: x
                                .get("resetsAt")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let balance = v.get("balance").and_then(Value::as_object).map(|o| {
            let f = |k: &str| o.get(k).and_then(Value::as_f64);
            Balance {
                remaining: f("remaining"),
                funded: f("funded"),
                spent: f("spent"),
                currency: o
                    .get("currency")
                    .and_then(Value::as_str)
                    .unwrap_or("USD")
                    .to_string(),
                estimated: o.get("estimated").and_then(Value::as_bool).unwrap_or(true),
            }
        });

        let reset_credits = v
            .get("resetCredits")
            .and_then(Value::as_object)
            .and_then(|o| {
                Some(ResetCredits {
                    available: o.get("available")?.as_u64()?,
                    next_expires_at: o
                        .get("nextExpiresAt")
                        .and_then(Value::as_str)
                        .filter(|t| !t.is_empty())
                        .map(str::to_string),
                })
            });

        // `messageCount` is the upstream key and it does NOT hold a message
        // count — every collector puts that day's TOKEN total in it, which is
        // why today's entry equals `todayTotalTokens` exactly. Named for what it
        // carries here, so nothing downstream has to remember the lie.
        let recent_days = v
            .get("recentDays")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|x| Day {
                        date: x
                            .get("date")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        tokens: x
                            .get("messageCount")
                            .or_else(|| x.get("tokens"))
                            .and_then(Value::as_u64),
                    })
                    .collect()
            })
            .unwrap_or_default();

        let mut models: Vec<ModelUse> = v
            .get("modelUsage")
            .and_then(Value::as_object)
            .map(|o| {
                o.iter()
                    .map(|(model, m)| {
                        let g = |k: &str| m.get(k).and_then(Value::as_u64);
                        ModelUse {
                            model: model.clone(),
                            input: g("inputTokens"),
                            output: g("outputTokens"),
                            cache_read: g("cacheReadInputTokens"),
                            cache_create: g("cacheCreationInputTokens"),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        models.sort_by(|a, b| b.total().cmp(&a.total()).then(a.model.cmp(&b.model)));

        Some(Record {
            name: {
                let n = s("name");
                if n.is_empty() {
                    id.clone()
                } else {
                    n
                }
            },
            id,
            tier_label: s("tierLabel"),
            status_text: s("usageStatusText"),
            auth_help: s("authHelpText"),
            ready: b("ready", false),
            has_prompt_stats: b("hasPromptStats", true),
            limits,
            balance,
            reset_credits,
            today_prompts: u("todayPrompts"),
            today_sessions: u("todaySessions"),
            today_tokens: u("todayTotalTokens"),
            recent_days,
            models,
            total_prompts: u("totalPrompts"),
            total_sessions: u("totalSessions"),
            active_days: u("activeDays"),
            updated_at: s("updatedAt"),
        })
    }

    /// Every token in the reporting window, across models. `None` when no
    /// model came with a count.
    pub fn total_tokens(&self) -> Option<u64> {
        sum_known(self.models.iter().map(ModelUse::total))
    }

    /// Whether this record counted any use at all. An unknown count is no
    /// evidence of use.
    fn counted_use(&self) -> bool {
        [self.total_prompts, self.active_days, self.total_tokens()]
            .into_iter()
            .flatten()
            .any(|n| n > 0)
    }

    /// The limit under the most pressure, which is the one worth showing when
    /// there is only room for one number. Only a limit with a reading can be
    /// under pressure, so one without a number is never picked; `None` when no
    /// limit carries a number.
    pub fn worst_limit(&self) -> Option<&Limit> {
        self.limits
            .iter()
            .filter(|l| l.percent.is_some())
            .max_by(|a, b| by_spent(a.percent, b.percent))
    }

    /// Does this record have anything to draw? `ready` is the collector's own
    /// verdict, but a record carrying limits or tokens is worth showing whatever
    /// it claims — the flag goes false on a transport failure that left real
    /// local stats intact.
    pub fn has_content(&self) -> bool {
        self.ready || !self.limits.is_empty() || self.total_tokens().is_some_and(|n| n > 0)
    }

    /// Does this record earn an allowance row in the left bar? The rows are
    /// rails for limits and a balance, so a record with either earns one. So
    /// does a subscription somebody has used whose reading failed (a sign-in
    /// that lapsed): its hatched row is how the person learns to sign in
    /// again. Everything else is a collector for a vendor nobody here pays,
    /// and Omarchy now writes one for each of twenty-three vendors. Parker,
    /// 2026-11-10: *"all subscriptions shown … I only have 2"*, then *"empty
    /// subscriptions not shown"*.
    pub fn earns_a_slot_row(&self) -> bool {
        !self.limits.is_empty()
            || self.balance.is_some()
            || (self.counted_use() && !self.status_text.is_empty())
    }
}

/// `$XDG_STATE_HOME`, or the spec's fallback.
fn state_home(home: &Path) -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".local/state"))
}

/// Where records are looked for, in order. TD's own directory comes last so that
/// a record it wrote itself never shadows a fresher one somebody else collected;
/// [`read_all`] resolves the overlap by `updatedAt`, not by position.
pub fn dirs(home: &Path) -> Vec<PathBuf> {
    let state = state_home(home);
    vec![
        state.join("omarchy/agents/usage"),
        state.join("terminal-delight/agents/usage"),
    ]
}

/// Read every record on disk, newest-wins per `id`, heaviest subscription first.
///
/// Never fails: a missing directory, an unreadable file and a truncated record
/// are all simply absent from the result. There is no error state to render,
/// because "nothing collected anything yet" and "the collector is broken" look
/// identical from here and the panel says so in one line either way.
pub fn read_all(home: &Path) -> Vec<Record> {
    let mut out: Vec<Record> = Vec::new();
    for dir in dirs(home) {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let path = e.path();
            if path.extension().and_then(|x| x.to_str()) != Some("json") {
                continue;
            }
            let Ok(txt) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Ok(v) = serde_json::from_str::<Value>(&txt) else {
                continue;
            };
            let Some(rec) = Record::from_json(&v) else {
                continue;
            };
            match out.iter_mut().find(|r| r.id == rec.id) {
                // String compare is right for RFC3339 in the same offset, and
                // every collector stamps UTC. A tie keeps what we already had.
                Some(prev) if rec.updated_at > prev.updated_at => *prev = rec,
                Some(_) => {}
                None => out.push(rec),
            }
        }
    }
    out.sort_by(|a, b| {
        b.has_content()
            .cmp(&a.has_content())
            .then(b.total_tokens().cmp(&a.total_tokens()))
            .then(a.name.cmp(&b.name))
    });
    out
}

// ----------------------------------------------------------------------------
// the collectors, compiled in
// ----------------------------------------------------------------------------

/// The vendored collectors: `(id, source)`. Copies of Omarchy's, carried inside
/// the binary so that a machine with neither Omarchy nor a plugin still has
/// something that can write a record — see `vendor/README.md` for the
/// provenance, the one marked edit (Codex's limit buckets and reset credits)
/// and how to check for drift.
///
/// They are Python because they are upstream's. They were byte-identical so a
/// re-sync was a `cp`; upstream's now import a shared module from the Omarchy
/// shell and no longer run alone, so fixes are ported by hand until issue 1402
/// settles whether to vendor that module or own the collectors.
pub const COLLECTORS: &[(&str, &str)] = &[
    ("claude", include_str!("vendor/omarchy-agent-usage-claude")),
    ("codex", include_str!("vendor/omarchy-agent-usage-codex")),
    (
        "fireworks",
        include_str!("vendor/omarchy-agent-usage-fireworks"),
    ),
    ("grok", include_str!("vendor/omarchy-agent-usage-grok")),
];

/// Where the compiled-in collectors are unpacked to be run.
fn collector_dir(home: &Path) -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".cache"))
        .join("terminal-delight/agent-usage")
}

/// Where records this binary collected are published. Deliberately NOT Omarchy's
/// directory: on a machine with both, each writes its own and [`read_all`]
/// resolves the overlap by `updatedAt` rather than by one clobbering the other.
pub fn own_dir(home: &Path) -> PathBuf {
    state_home(home).join("terminal-delight/agents/usage")
}

/// Unpack one collector to disk if what is there is not already it, and return
/// its path. Rewritten only on a content change, so the common run is a read.
fn unpack(home: &Path, id: &str, src: &str) -> Result<PathBuf, String> {
    let dir = collector_dir(home);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(format!("omarchy-agent-usage-{id}"));
    let stale = std::fs::read_to_string(&path)
        .map(|cur| cur != src)
        .unwrap_or(true);
    if stale {
        std::fs::write(&path, src).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(path)
}

/// How long one collector may take, and a whole round of them. They talk to
/// vendors, and one that never answers would keep the card on "refreshing".
const ONE_BUDGET: std::time::Duration = std::time::Duration::from_secs(120);
const ALL_BUDGET: std::time::Duration = std::time::Duration::from_secs(300);

/// Run one collector and publish its record. Returns the record's id on success.
///
/// The collector's stdout is parsed before anything is written: a collector that
/// dies mid-print, or prints a traceback, must not leave half a record on disk
/// for the panel to read as truth. The write is atomic for the same reason.
pub fn collect_one(home: &Path, id: &str, src: &str) -> Result<String, String> {
    let script = unpack(home, id, src)?;
    let mut python = std::process::Command::new("python3");
    python.arg(&script);
    let out = crate::engstate::run_command(python, "python3", ONE_BUDGET, 4 << 20, 64 << 10)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                "python3 not found — the bundled collectors need it".to_string()
            } else {
                format!("python3: {e}")
            }
        })?;
    if out.code != 0 {
        let err = String::from_utf8_lossy(&out.err);
        let line = err.lines().last().unwrap_or("collector failed").trim();
        return Err(format!("{id}: {line}"));
    }
    let text = String::from_utf8_lossy(&out.out);
    let v: Value = serde_json::from_str(text.trim())
        .map_err(|e| format!("{id}: collector printed no usable JSON ({e})"))?;
    let rec = Record::from_json(&v).ok_or_else(|| format!("{id}: record has no id"))?;

    let dir = own_dir(home);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let final_path = dir.join(format!("{}.json", rec.id));
    let tmp = dir.join(format!(".{}.json.tmp", rec.id));
    std::fs::write(&tmp, text.trim().as_bytes()).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &final_path).map_err(|e| format!("{}: {e}", final_path.display()))?;
    Ok(rec.id)
}

/// `terminal-delight agent-usage …` — run the compiled-in collectors and publish
/// one record per subscription. A plain subprocess: no window, no gpui.
///
/// One collector failing never fails the run. A machine signed in to Claude and
/// not to Codex is the normal case, and a Codex error that suppressed Claude's
/// numbers would be the panel lying about a subscription that is working fine.
pub fn run_cli(args: &[String]) -> i32 {
    let home = crate::session::home_dir();
    let mut only: Option<&str> = None;
    let mut verb = "update";
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "update" | "list" | "where" => verb = Box::leak(args[i].clone().into_boxed_str()),
            "--only" => {
                i += 1;
                match args.get(i) {
                    Some(a) => only = Some(Box::leak(a.clone().into_boxed_str())),
                    None => {
                        eprintln!("agent-usage: --only needs a collector id");
                        return 2;
                    }
                }
            }
            "-h" | "--help" => {
                println!("{USAGE_CLI_HELP}");
                return 0;
            }
            other => {
                eprintln!("agent-usage: unknown argument {other:?}\n\n{USAGE_CLI_HELP}");
                return 2;
            }
        }
        i += 1;
    }

    match verb {
        "list" => {
            for (id, _) in COLLECTORS {
                println!("{id}");
            }
            0
        }
        "where" => {
            for d in dirs(&home) {
                println!("{}", d.display());
            }
            0
        }
        _ => {
            let mut ok = 0usize;
            let mut failed = 0usize;
            for (id, src) in COLLECTORS {
                if only.is_some_and(|o| o != *id) {
                    continue;
                }
                match collect_one(&home, id, src) {
                    Ok(written) => {
                        ok += 1;
                        println!("{written}");
                    }
                    Err(e) => {
                        failed += 1;
                        eprintln!("agent-usage: {e}");
                    }
                }
            }
            if ok == 0 && failed > 0 {
                1
            } else {
                0
            }
        }
    }
}

const USAGE_CLI_HELP: &str = "\
terminal-delight agent-usage [update|list|where] [--only <id>]

  update   run every compiled-in collector and publish its record (default)
  list     print the collector ids this binary carries
  where    print the directories the usage panel reads, in order

Records are written to ${XDG_STATE_HOME:-~/.local/state}/terminal-delight/agents/usage/.
The collectors are Omarchy's, vendored unedited (MIT); they need python3.";

/// The command that regenerates every record.
///
/// Omarchy's updater is preferred when present: it is already wired to that box's
/// collectors AND to its per-agent enable/disable settings, so using it respects
/// a subscription the user turned off. Then a `td-agent-usage` on `PATH`, for
/// anyone who packages the collectors separately. Failing both, **this binary**,
/// which carries them — so the answer is only `None` if we cannot find our own
/// executable, which is not a case worth designing around but is a case worth
/// not panicking on.
pub fn refresh_command(home: &Path) -> Option<(String, Vec<String>)> {
    if let Some(p) = which("omarchy-agent-usage-update") {
        return Some((p, vec![]));
    }
    if let Some(p) = which("td-agent-usage") {
        return Some((p, vec!["update".into()]));
    }
    let local = home.join(".local/bin/td-agent-usage");
    if local.is_file() {
        return Some((local.to_string_lossy().into_owned(), vec!["update".into()]));
    }
    std::env::current_exe().ok().map(|exe| {
        (
            exe.to_string_lossy().into_owned(),
            vec!["agent-usage".into(), "update".into()],
        )
    })
}

/// Run the updater and wait for it. Slow on purpose — it is talking to vendor
/// endpoints — so this belongs on a background thread, never on the frame.
///
/// The error is drawn on the usage card, so what this function says itself is
/// in the reader's language. A line the updater printed on stderr is passed
/// through as it printed it — that is the collector's CLI talking, in English.
pub fn refresh(home: &Path) -> Result<(), String> {
    let p = crate::lang::current().strings().parts;
    let Some((cmd, args)) = refresh_command(home) else {
        return Err(p.usage_err_no_collector.into());
    };
    let mut updater = std::process::Command::new(&cmd);
    updater.args(&args);
    let out = crate::engstate::run_command(updater, &cmd, ALL_BUDGET, 4 << 20, 64 << 10).map_err(
        |e| {
            crate::lang::fill(
                p.usage_err_could_not_run,
                &[("cmd", &cmd), ("e", &e.to_string())],
            )
        },
    )?;
    if out.code == 0 {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.err);
        let line = err
            .lines()
            .next()
            .unwrap_or(p.usage_err_collector_failed)
            .trim();
        Err(line.to_string())
    }
}

fn which(bin: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(bin))
        .find(|c| c.is_file())
        .map(|c| c.to_string_lossy().into_owned())
}

// ----------------------------------------------------------------------------
// time, in the two shapes this panel needs
// ----------------------------------------------------------------------------

/// Seconds since the epoch for an RFC3339 instant, or `None` if it isn't one.
///
/// Written out rather than pulled in: TD's whole dependency list is four crates
/// and a patched gpui, and this needs one date shape from one trusted writer —
/// `2026-09-02T19:59:59.724228+00:00`, `…Z`, or a bare local-looking stamp.
/// Fractional seconds are skipped, not rounded; a reset countdown does not care.
pub fn parse_epoch(ts: &str) -> Option<i64> {
    let b = ts.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let num = |a: usize, z: usize| ts.get(a..z)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (h, mi, s) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    let mut secs = days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + s;
    // Trailing zone: Z, ±HH:MM or ±HHMM. Anything else is read as UTC, which is
    // what every collector writes anyway.
    let rest = &ts[19..];
    let zone = rest.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    if let Some(sign) = zone.chars().next() {
        if sign == '+' || sign == '-' {
            let z = &zone[1..].replace(':', "");
            if z.len() >= 4 {
                // By `get`, not by index: the zone is whatever the file says,
                // and a multi-byte character there is not a char boundary.
                let oh: i64 = z.get(0..2)?.parse().ok()?;
                let om: i64 = z.get(2..4)?.parse().ok()?;
                let off = oh * 3600 + om * 60;
                secs += if sign == '-' { off } else { -off };
            }
        }
    }
    Some(secs)
}

/// Days from 1970-01-01 to y-m-d, proleptic Gregorian. Hinnant's `days_from_civil`.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Now, in seconds since the epoch.
pub fn now_epoch() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// "6.2 days", "14 hours", "8h 21m", "12m" — how long until `ts`. `None` when
/// the stamp is unparseable or already past, so a stale window renders as
/// nothing rather than as a confident negative.
#[cfg(test)]
pub fn until(ts: &str, now: i64) -> Option<String> {
    until_in(ts, now, crate::lang::Lang::En)
}

/// [`until`], with the units in `l`.
pub fn until_in(ts: &str, now: i64, l: crate::lang::Lang) -> Option<String> {
    let then = parse_epoch(ts)?;
    let left = then - now;
    if left <= 0 {
        return None;
    }
    Some(countdown(left, l))
}

/// The reset worth shouting about: the countdown of the ceiling closest to
/// full, among those whose reset is still ahead. That is the clock that frees
/// the plan up. `None` when no limit carries a future reset — never a made-up
/// countdown.
pub fn headline_reset(
    limits: &[Limit],
    now: i64,
    l: crate::lang::Lang,
) -> Option<(&Limit, String)> {
    limits
        .iter()
        .filter_map(|x| until_in(&x.resets_at, now, l).map(|t| (x, t)))
        .max_by(|a, b| by_spent(a.0.percent, b.0.percent))
}

/// Orders two spend readings, a known one above an unknown one: a window with
/// no number cannot be the one closest to full, but its reset clock is still
/// worth showing when it is the only clock there is.
fn by_spent(a: Option<f32>, b: Option<f32>) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (Some(a), Some(b)) => a.total_cmp(&b),
        (Some(_), None) => Ordering::Greater,
        (None, Some(_)) => Ordering::Less,
        (None, None) => Ordering::Equal,
    }
}

/// A reset countdown at the precision a person plans with. Parker,
/// 2026-11-30: minutes only once a reset is single-digit hours away ("8 hours
/// and 21 minutes"), and far out "6.2 days" rather than "6d 4h". Between ten
/// hours and a day, whole hours. "ago" keeps [`compact_duration`].
fn countdown(secs: i64, l: crate::lang::Lang) -> String {
    const HOUR: i64 = 3600;
    const DAY: i64 = 86_400;
    let p = l.strings().parts;
    if secs >= DAY {
        // tenths of a day, rounded: 6 days 4 hours is 6.17, said "6.2"
        let tenths = (secs * 10 + DAY / 2) / DAY;
        crate::lang::fill(
            p.usage_dur_days,
            &[
                ("i", &(tenths / 10).to_string()),
                ("f", &(tenths % 10).to_string()),
            ],
        )
    } else if secs >= 10 * HOUR {
        crate::lang::fill(p.usage_dur_hours, &[("h", &(secs / HOUR).to_string())])
    } else {
        compact_duration(secs, l)
    }
}

/// "just now", "4m ago", "3h ago" — how long since `ts`.
#[cfg(test)]
pub fn since(ts: &str, now: i64) -> Option<String> {
    since_in(ts, now, crate::lang::Lang::En)
}

/// [`since`], worded in `l`.
pub fn since_in(ts: &str, now: i64, l: crate::lang::Lang) -> Option<String> {
    let then = parse_epoch(ts)?;
    let ago = now - then;
    let p = l.strings().parts;
    if ago < 45 {
        return Some(p.usage_just_now.into());
    }
    Some(crate::lang::fill(
        p.usage_ago,
        &[("dur", &compact_duration(ago, l))],
    ))
}

/// "Mon", "Tue", … for a bare `YYYY-MM-DD`, empty when it isn't one.
#[cfg(test)]
pub fn weekday(date: &str) -> &'static str {
    weekday_in(date, crate::lang::Lang::En)
}

/// [`weekday`] in `l`. The epoch began on a Thursday, which is why the table
/// starts there.
pub fn weekday_in(date: &str, l: crate::lang::Lang) -> &'static str {
    let p = l.strings().parts;
    let names: [&'static str; 7] = [
        p.usage_weekday_thu,
        p.usage_weekday_fri,
        p.usage_weekday_sat,
        p.usage_weekday_sun,
        p.usage_weekday_mon,
        p.usage_weekday_tue,
        p.usage_weekday_wed,
    ];
    match parse_epoch(&format!("{date}T00:00:00Z")) {
        Some(e) => names[(((e / 86_400) % 7 + 7) % 7) as usize],
        None => "",
    }
}

fn compact_duration(secs: i64, l: crate::lang::Lang) -> String {
    let (d, h, m) = (secs / 86_400, (secs % 86_400) / 3600, (secs % 3600) / 60);
    let p = l.strings().parts;
    let n = |v: i64| v.to_string();
    if d > 0 {
        crate::lang::fill(p.usage_dur_dh, &[("d", &n(d)), ("h", &n(h))])
    } else if h > 0 {
        crate::lang::fill(p.usage_dur_hm, &[("h", &n(h)), ("m", &n(m))])
    } else {
        crate::lang::fill(p.usage_dur_m, &[("m", &n(m.max(1)))])
    }
}

// ----------------------------------------------------------------------------
// pace — on track, banked, behind, or way over, for one limit window
// ----------------------------------------------------------------------------

/// Where a limit window stands against an even spend across it. Derived, not
/// collected — the one exception to this module's "nothing on this side is
/// estimated" rule, because "on pace" is a relationship between two numbers
/// (percent spent, percent of the window elapsed) neither collector reports on
/// its own, and Parker asked for it directly: the burndown and the pace state,
/// under the top bars, 2026-10-14.
///
/// Deliberately NOT a burn-rate countdown ("back in 8h 36m"). That needs two
/// samples over time to get a real rate; a single snapshot only has `percent`
/// *now*, and a rate guessed from one point is a number nobody measured.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pace {
    /// 0.0..=1.0 — how far through the window the clock is, right now.
    pub elapsed: f32,
    /// `percent - elapsed`. Positive: spending faster than the clock. Negative:
    /// slower — banked.
    pub delta: f32,
    pub verdict: PaceVerdict,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaceVerdict {
    /// Within 5 points of an even spend either side — Burn Bar's own line for
    /// where "over" starts, applied symmetrically.
    OnPace,
    /// More than 5 points under an even spend.
    Banked,
    /// 5 to 20 points over.
    Behind,
    /// More than 20 points over. The 20 is a judgment call, not a vendor's
    /// number — nothing observed fixes where "behind" becomes "way over".
    WayOver,
}

impl PaceVerdict {
    fn from_delta(delta: f32) -> Self {
        if delta > 0.20 {
            PaceVerdict::WayOver
        } else if delta > 0.05 {
            PaceVerdict::Behind
        } else if delta < -0.05 {
            PaceVerdict::Banked
        } else {
            PaceVerdict::OnPace
        }
    }

    /// The verdict chip in `l`.
    pub fn label_in(self, l: crate::lang::Lang) -> &'static str {
        let ui = l.strings().ui;
        match self {
            PaceVerdict::OnPace => ui.use_verdict_on_pace,
            PaceVerdict::Banked => ui.use_verdict_banked,
            PaceVerdict::Behind => ui.use_verdict_behind,
            PaceVerdict::WayOver => ui.use_verdict_way_over,
        }
    }
}

/// The window length a label names, in seconds — parsed from its own
/// parenthesized "(N-hour)"/"(N-day)" where one is given (Claude's and
/// Codex's labels both carry it), else a fallback read off the word "Weekly"
/// or "Session" (Grok's "Weekly" limit has no parenthetical). `None` for a
/// label naming neither — a window whose length cannot be known cannot have a
/// pace computed for it, and should not be guessed.
fn window_seconds(label: &str) -> Option<i64> {
    // The label is the vendor's own words, so nothing about it is assumed: a
    // `)` may come first, and a parenthetical may name a model instead.
    let named = label.split_once('(').and_then(|(_, rest)| {
        let (num, unit) = rest.split(')').next()?.split_once('-')?;
        let n: i64 = num.trim().parse().ok()?;
        match unit.trim().trim_end_matches('s') {
            "hour" => n.checked_mul(3600),
            "day" => n.checked_mul(86_400),
            _ => None,
        }
        .filter(|secs| *secs > 0)
    });
    if named.is_some() {
        return named;
    }
    if label.contains("Weekly") {
        return Some(7 * 86_400);
    }
    if label.contains("Session") {
        return Some(5 * 3600);
    }
    None
}

/// `None` when the window's length, its reset instant or its spend cannot be
/// read — a limit a collector published without a `resetsAt` or a `percent`,
/// for instance — rather than a pace computed against a guess.
pub fn pace(limit: &Limit, now: i64) -> Option<Pace> {
    let spent = limit.percent?;
    let secs = window_seconds(&limit.label)?;
    let reset = parse_epoch(&limit.resets_at)?;
    let start = reset - secs;
    let elapsed = ((now - start) as f32 / secs as f32).clamp(0.0, 1.0);
    let delta = spent - elapsed;
    Some(Pace {
        elapsed,
        delta,
        verdict: PaceVerdict::from_delta(delta),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The label is drawn from another program's file on the window's own
    /// thread, so no wording of it may panic. Mutation: slicing from `(` to the
    /// first `)` panics on the first of the odd ones.
    #[test]
    fn a_window_length_is_read_from_any_label_or_not_at_all() {
        for (label, want) in [
            ("Session (5-hour)", Some(5 * 3600)),
            ("Weekly (7-day)", Some(7 * 86_400)),
            ("Weekly", Some(7 * 86_400)),
            ("Weekly (Opus)", Some(7 * 86_400)),
            (":) Weekly (7-days", Some(7 * 86_400)),
            ("Weekly (0-day)", Some(7 * 86_400)),
            ("Credits (9223372036854775807-day)", None),
            ("Monthly (30-moon)", None),
            (")(", None),
            ("", None),
        ] {
            assert_eq!(window_seconds(label), want, "{label:?}");
        }
    }

    const CLAUDE: &str = r#"{
      "schemaVersion":1,"id":"claude","name":"Claude Code","ready":true,
      "tierLabel":"Max 20x","usageStatusText":"","authHelpText":"login",
      "updatedAt":"2026-09-02T16:12:19.808926+00:00",
      "limits":[{"label":"Session (5-hour)","percent":0.22,"resetsAt":"2026-09-02T19:59:59+00:00"},
                {"label":"Weekly (7-day)","percent":0.32,"resetsAt":"2026-09-07T16:59:59+00:00"}],
      "todayPrompts":2568,"todaySessions":20,"todayTotalTokens":680266339,
      "recentDays":[{"date":"2026-09-01","messageCount":757994890},
                    {"date":"2026-09-02","messageCount":680266339}],
      "modelUsage":{"claude-sonnet-5":{"inputTokens":384,"outputTokens":1014,
                                        "cacheReadInputTokens":24917886,"cacheCreationInputTokens":546708},
                    "claude-opus-5":{"inputTokens":12978,"outputTokens":5667499,
                                      "cacheReadInputTokens":1407140196,"cacheCreationInputTokens":34309740}},
      "totalPrompts":8241,"totalSessions":64,"activeDays":4
    }"#;

    fn parse(s: &str) -> Record {
        Record::from_json(&serde_json::from_str(s).unwrap()).unwrap()
    }

    #[test]
    fn parses_a_real_claude_record() {
        let r = parse(CLAUDE);
        assert_eq!(r.id, "claude");
        assert_eq!(r.name, "Claude Code");
        assert_eq!(r.tier_label, "Max 20x");
        assert!(r.ready);
        assert_eq!(r.limits.len(), 2);
        assert_eq!(r.today_tokens, Some(680_266_339));
        // hasPromptStats is absent here and must default TRUE — only a collector
        // that cannot see prompts says so, and it says so explicitly.
        assert!(r.has_prompt_stats);
    }

    #[test]
    fn day_rows_carry_tokens_despite_the_upstream_key() {
        let r = parse(CLAUDE);
        let today = r.recent_days.last().unwrap();
        assert_eq!(today.date, "2026-09-02");
        assert_eq!(today.tokens, r.today_tokens);
    }

    #[test]
    fn models_sort_heaviest_first_and_total_includes_cache() {
        let r = parse(CLAUDE);
        assert_eq!(r.models[0].model, "claude-opus-5");
        assert!(r.models[0].total() > r.models[1].total());
        assert_eq!(r.models[1].total(), Some(384 + 1014 + 24_917_886 + 546_708));
    }

    #[test]
    fn worst_limit_is_the_one_under_pressure() {
        let r = parse(CLAUDE);
        assert_eq!(r.worst_limit().unwrap().label, "Weekly (7-day)");
    }

    /// Only a record with something for the rails, or a used subscription
    /// whose reading failed, earns an allowance row. The cases are the
    /// shapes Omarchy wrote on this machine on 2026-11-10, where 23 records
    /// sat on disk for 2 subscriptions.
    ///
    /// Mutation-tested: keeping the `ready` flag as a reason lets the cursor
    /// record through; dropping the lapsed-sign-in case loses the claude one.
    #[test]
    fn only_a_subscription_with_something_to_say_earns_a_slot_row() {
        use serde_json::json;
        let rec = |v: serde_json::Value| Record::from_json(&v).expect("a record");
        let limit = json!([{"label": "Weekly (7-day)", "percent": 53.0}]);
        let cases = [
            // Antigravity: a collector for a vendor never used.
            (json!({"id": "agy", "ready": false}), false),
            // Cursor: says ready, waits for a sign-in nobody made, never used.
            (
                json!({"id": "cursor", "ready": true, "usageStatusText": "Waiting for auth"}),
                false,
            ),
            // OpenCode: used, but publishes no allowance and no balance.
            (
                json!({"id": "opencode", "ready": true, "totalPrompts": 13}),
                false,
            ),
            // Claude and Codex: limits to draw.
            (
                json!({"id": "claude", "ready": true, "limits": limit}),
                true,
            ),
            // A prepaid account: a balance to draw.
            (
                json!({"id": "fireworks", "balance": {"remaining": 4.5, "currency": "USD"}}),
                true,
            ),
            // Claude after the sign-in lapsed: no limits, but used, and the
            // hatched row is what says to sign in again.
            (
                json!({"id": "claude", "ready": false, "totalPrompts": 1869,
                       "usageStatusText": "Sign-in expired"}),
                true,
            ),
        ];
        for (v, earns) in cases {
            let r = rec(v);
            assert_eq!(r.earns_a_slot_row(), earns, "{}", r.id);
        }
    }

    #[test]
    fn a_record_without_an_id_is_not_a_record() {
        assert!(Record::from_json(&serde_json::json!({"name": "nameless"})).is_none());
        assert!(Record::from_json(&serde_json::json!({"id": ""})).is_none());
    }

    #[test]
    fn a_limit_may_name_itself_with_title() {
        let r = parse(r#"{"id":"x","limits":[{"title":"Fable Weekly","percent":0.34}]}"#);
        assert_eq!(r.limits[0].label, "Fable Weekly");
    }

    #[test]
    fn prepaid_balance_parses_and_defaults_to_estimated() {
        let r = parse(r#"{"id":"fireworks","balance":{"remaining":12.5,"funded":20,"spent":7.5}}"#);
        let b = r.balance.unwrap();
        assert_eq!(b.remaining, Some(12.5));
        assert_eq!(b.funded, Some(20.0));
        assert_eq!(b.spent, Some(7.5));
        assert_eq!(b.currency, "USD");
        assert!(b.estimated);
    }

    /// Issue 1571: a balance that sends only what is left has no funded figure
    /// and no spend. Both stay unknown; neither becomes 0.00, which drew the
    /// money still there as fully drained.
    #[test]
    fn a_balance_without_funded_or_spent_reads_them_as_unknown() {
        let r = parse(r#"{"id":"fireworks","balance":{"remaining":4.5,"currency":"USD"}}"#);
        let b = r.balance.unwrap();
        assert_eq!(b.remaining, Some(4.5));
        assert_eq!(b.funded, None);
        assert_eq!(b.spent, None);
    }

    /// Issue 799: a limit that names its window and sends no `percent` is no
    /// reading. It is not 0% spent, it is not the limit under the most
    /// pressure, and no pace is computed from it.
    #[test]
    fn a_limit_without_a_percent_is_no_reading() {
        let now = 1_800_000_000i64;
        let reset = fmt_rfc3339(now + 86_400);
        let r = parse(&format!(
            r#"{{"id":"x","ready":true,"limits":[
                {{"label":"Weekly (7-day)","resetsAt":"{reset}"}},
                {{"label":"Session (5-hour)","percent":0.2}}]}}"#
        ));
        assert_eq!(r.limits[0].label, "Weekly (7-day)");
        assert_eq!(r.limits[0].percent, None);
        assert_eq!(pace(&r.limits[0], now), None, "no spend, no pace");
        assert_eq!(
            r.worst_limit().map(|l| l.label.as_str()),
            Some("Session (5-hour)"),
            "a window with no number is never the one under the most pressure"
        );
        // Its reset clock is still known, and is the only clock there is.
        let (hl, _) = headline_reset(&r.limits, now, crate::lang::Lang::En).unwrap();
        assert_eq!(hl.label, "Weekly (7-day)");

        let none = parse(r#"{"id":"x","limits":[{"label":"Weekly (7-day)"}]}"#);
        assert_eq!(none.worst_limit(), None, "no number anywhere, no worst");
    }

    /// Issue 1671: a count the collector did not send is unknown, and reads as
    /// a dash; a count of zero is a zero. Both used to read as 0.
    #[test]
    fn a_count_nobody_reported_is_not_zero() {
        let said = parse(
            r#"{"id":"codex","todayTotalTokens":0,"todayPrompts":0,"totalPrompts":0,
                "recentDays":[{"date":"2026-09-01","messageCount":0}],
                "modelUsage":{"m":{"inputTokens":0}}}"#,
        );
        let silent =
            parse(r#"{"id":"codex","recentDays":[{"date":"2026-09-01"}],"modelUsage":{"m":{}}}"#);
        assert_eq!(said.today_tokens, Some(0));
        assert_eq!(silent.today_tokens, None);
        assert_eq!(silent.today_prompts, None);
        assert_eq!(silent.total_prompts, None);
        assert_eq!(said.recent_days[0].tokens, Some(0));
        assert_eq!(silent.recent_days[0].tokens, None);
        assert_eq!(said.models[0].total(), Some(0));
        assert_eq!(silent.models[0].total(), None);
        assert_eq!(silent.total_tokens(), None);
        assert_eq!(count(said.today_prompts), "0");
        assert_eq!(count(silent.today_prompts), "\u{2014}");
        // A part nobody sent stays out of a sum of parts that were.
        assert_eq!(sum_known([Some(2), None, Some(3)]), Some(5));
        // And silence is no evidence that a subscription was used.
        let lapsed = parse(r#"{"id":"codex","usageStatusText":"Sign-in expired"}"#);
        assert!(!lapsed.earns_a_slot_row());
        assert!(!lapsed.has_content());
    }

    #[test]
    fn an_unready_record_with_numbers_still_has_content() {
        // A transport failure sets ready=false while local stats survive; hiding
        // that record would throw away the only numbers the user has.
        let r = parse(
            r#"{"id":"codex","ready":false,
                "modelUsage":{"gpt-5":{"inputTokens":10,"outputTokens":5}}}"#,
        );
        assert!(!r.ready);
        assert!(r.has_content());
        let empty = parse(r#"{"id":"nothing","ready":false}"#);
        assert!(!empty.has_content());
    }

    #[test]
    fn epoch_round_trips_the_shapes_collectors_write() {
        assert_eq!(parse_epoch("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_epoch("2026-09-02T19:59:59.724228+00:00"),
            Some(1_788_379_199)
        );
    }

    #[test]
    fn epoch_applies_the_offset_in_the_right_direction() {
        let utc = parse_epoch("2026-09-02T12:00:00Z").unwrap();
        // -07:00 is seven hours BEHIND UTC, so the same wall clock is later.
        assert_eq!(
            parse_epoch("2026-09-02T12:00:00-07:00").unwrap(),
            utc + 25_200
        );
        assert_eq!(
            parse_epoch("2026-09-02T12:00:00+02:00").unwrap(),
            utc - 7_200
        );
        assert_eq!(
            parse_epoch("2026-09-02T12:00:00+0200").unwrap(),
            utc - 7_200
        );
    }

    #[test]
    fn garbage_is_not_a_timestamp() {
        assert!(parse_epoch("").is_none());
        assert!(parse_epoch("soon").is_none());
        assert!(parse_epoch("2026-13-02T12:00:00Z").is_none());
    }

    #[test]
    fn every_vendored_collector_is_a_python3_script_that_prints_a_record() {
        // Compiled in, so a corrupt or truncated vendor file is a BUILD-time
        // problem here rather than a runtime mystery on somebody's machine.
        assert_eq!(COLLECTORS.len(), 4);
        for (id, src) in COLLECTORS {
            assert!(
                src.starts_with("#!/usr/bin/python3"),
                "{id}: not a python3 script"
            );
            assert!(
                src.len() > 5_000,
                "{id}: suspiciously short ({} bytes)",
                src.len()
            );
            assert!(
                src.contains("json.dumps"),
                "{id}: does not look like it prints a record"
            );
        }
        let ids: Vec<&str> = COLLECTORS.iter().map(|(i, _)| *i).collect();
        assert_eq!(ids, ["claude", "codex", "fireworks", "grok"]);
    }

    #[test]
    fn the_binary_is_its_own_last_resort_collector() {
        // With the collectors compiled in there is always something to run, so
        // the panel's "nothing can write these" state is effectively unreachable
        // — which is the point of vendoring them.
        let home = Path::new("/nonexistent-home");
        let (cmd, args) = refresh_command(home).expect("this binary can always collect");
        if !cmd.ends_with("omarchy-agent-usage-update") && !cmd.ends_with("td-agent-usage") {
            assert_eq!(args, ["agent-usage", "update"]);
        }
    }

    #[test]
    fn records_are_published_to_tds_own_directory_not_omarchys() {
        let home = Path::new("/home/nobody");
        let own = own_dir(home);
        assert!(own.ends_with("terminal-delight/agents/usage"), "{own:?}");
        // and it is one of the directories the panel reads
        assert!(dirs(home).contains(&own));
    }

    #[test]
    fn weekdays_land_on_the_right_day() {
        // 1970-01-01 was a Thursday; 2026-09-02 is a Wednesday.
        assert_eq!(weekday("1970-01-01"), "Thu");
        assert_eq!(weekday("2026-09-02"), "Wed");
        assert_eq!(weekday("2026-09-06"), "Sun");
        assert_eq!(weekday("not-a-date"), "");
    }

    #[test]
    fn the_english_wrappers_are_the_english_table() {
        use crate::lang::Lang;
        let now = parse_epoch("2026-09-02T12:00:00Z").unwrap();
        for ts in [
            "2026-09-02T15:47:00Z",
            "2026-09-02T12:00:10Z",
            "2026-09-08T16:00:00Z",
            "2026-09-02T15:00:00Z",
        ] {
            assert_eq!(until_in(ts, now, Lang::En), until(ts, now));
            assert_eq!(
                since_in(ts, now + 864_000, Lang::En),
                since(ts, now + 864_000)
            );
        }
        // a whole hour keeps its zero minutes, as the hand-built format did
        assert_eq!(until("2026-09-02T15:00:00Z", now).as_deref(), Some("3h 0m"));
        assert_eq!(weekday_in("2026-09-06", Lang::En), "Sun");
    }

    #[test]
    fn the_headline_reset_is_the_fullest_ceiling_with_a_future_reset() {
        use crate::lang::Lang;
        let now = 1_800_000_000;
        let lim = |label: &str, percent: f32, resets_at: String| Limit {
            label: label.into(),
            percent: Some(percent),
            resets_at,
        };
        let limits = vec![
            lim("Session (5-hour)", 0.30, fmt_rfc3339(now + 2 * 3600)),
            lim("Weekly (7-day)", 0.91, fmt_rfc3339(now + 3600 + 16 * 60)),
            // fuller still, but its reset is already behind us: not a countdown
            lim("Stale", 0.99, fmt_rfc3339(now - 60)),
            // fullest of all, but the vendor never said when it resets
            lim("Unsaid", 1.0, String::new()),
        ];
        let (l, t) = headline_reset(&limits, now, Lang::En).unwrap();
        assert_eq!(l.label, "Weekly (7-day)");
        assert_eq!(t, "1h 16m");
        let none = vec![lim("Unsaid", 1.0, String::new())];
        assert!(
            headline_reset(&none, now, Lang::En).is_none(),
            "no reset is not a zero countdown"
        );
    }

    #[test]
    fn countdowns_read_the_way_a_person_says_them() {
        let now = parse_epoch("2026-09-02T12:00:00Z").unwrap();
        assert_eq!(
            until("2026-09-02T15:47:00Z", now).as_deref(),
            Some("3h 47m")
        );
        assert_eq!(until("2026-09-02T12:12:00Z", now).as_deref(), Some("12m"));
        // far out, tenths of a day; under a day, whole hours until single digits
        assert_eq!(
            until("2026-09-08T16:00:00Z", now).as_deref(),
            Some("6.2 days")
        );
        assert_eq!(
            until("2026-09-03T12:00:00Z", now).as_deref(),
            Some("1.0 days")
        );
        assert_eq!(
            until("2026-09-03T02:21:00Z", now).as_deref(),
            Some("14 hours")
        );
        assert_eq!(
            until("2026-09-02T22:00:00Z", now).as_deref(),
            Some("10 hours")
        );
        assert_eq!(
            until("2026-09-02T21:59:00Z", now).as_deref(),
            Some("9h 59m")
        );
        assert_eq!(
            until("2026-09-02T20:21:00Z", now).as_deref(),
            Some("8h 21m")
        );
        // a language with a decimal comma says it that way
        assert_eq!(
            until_in("2026-09-08T16:00:00Z", now, crate::lang::Lang::De).as_deref(),
            Some("6,2 Tage")
        );
        // a window that has already rolled over renders as nothing, never as -3h
        assert_eq!(until("2026-09-02T11:00:00Z", now), None);
        assert_eq!(
            since("2026-09-02T11:56:00Z", now).as_deref(),
            Some("4m ago")
        );
        assert_eq!(
            since("2026-09-02T11:59:50Z", now).as_deref(),
            Some("just now")
        );
    }

    fn week(percent: f32, hours_into_week: i64) -> Limit {
        let now = 1_800_000_000i64; // fixed instant, so the math is reproducible
        let reset = now + (7 * 86_400 - hours_into_week * 3600);
        Limit {
            label: "Weekly (7-day)".into(),
            percent: Some(percent),
            resets_at: fmt_rfc3339(reset),
        }
    }

    /// Civil date from days-since-epoch — Hinnant's `civil_from_days`, the
    /// exact inverse of `days_from_civil` above.
    fn civil_from_days(z: i64) -> (i64, i64, i64) {
        let z = z + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        (if m <= 2 { y + 1 } else { y }, m, d)
    }

    /// A real, calendar-correct RFC3339 instant for a given epoch — the test
    /// fixture's own round trip through `parse_epoch`/`days_from_civil`, so a
    /// multi-day offset (a week-long window, a stale reset) advances the date
    /// instead of only wrapping the time of day.
    fn fmt_rfc3339(epoch: i64) -> String {
        let days = epoch.div_euclid(86_400);
        let secs = epoch.rem_euclid(86_400);
        let (y, mo, d) = civil_from_days(days);
        let (h, mi, s) = (secs / 3600, (secs % 3600) / 60, secs % 60);
        format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}+00:00")
    }

    #[test]
    fn pace_is_none_without_a_parseable_window() {
        let now = 1_800_000_000i64;
        let l = Limit {
            label: "Mystery".into(),
            percent: Some(0.5),
            resets_at: fmt_rfc3339(now + 3600),
        };
        assert_eq!(
            pace(&l, now),
            None,
            "no window length can be read from the label"
        );

        let l2 = Limit {
            label: "Weekly (7-day)".into(),
            percent: Some(0.5),
            resets_at: String::new(),
        };
        assert_eq!(pace(&l2, now), None, "no resetsAt to anchor the window to");
    }

    #[test]
    fn pace_reads_on_pace_banked_behind_and_way_over() {
        let now = 1_800_000_000i64;
        // Exactly half the week elapsed, exactly half spent: dead on pace.
        let p = pace(&week(0.50, 7 * 24 / 2), now).unwrap();
        assert!((p.elapsed - 0.5).abs() < 0.01, "elapsed = {}", p.elapsed);
        assert!((p.delta).abs() < 0.01, "delta = {}", p.delta);
        assert_eq!(p.verdict, PaceVerdict::OnPace);

        // Half the week gone, a quarter spent: comfortably banked.
        let p = pace(&week(0.25, 7 * 24 / 2), now).unwrap();
        assert_eq!(p.verdict, PaceVerdict::Banked);
        assert!(p.delta < -0.05);

        // Half the week gone, 68% spent (today's real Claude reading): behind.
        let p = pace(&week(0.68, 7 * 24 / 2), now).unwrap();
        assert_eq!(p.verdict, PaceVerdict::Behind);

        // Ten percent of the week gone, 90% spent: way over.
        let p = pace(&week(0.90, 7 * 24 / 10), now).unwrap();
        assert_eq!(p.verdict, PaceVerdict::WayOver);
    }

    #[test]
    fn pace_elapsed_clamps_to_the_window_even_past_reset() {
        // A reset in the past (a stale record) must not read as elapsed > 1.0
        // or < 0.0 — the clamp is the guard against a confident nonsense number.
        let now = 1_800_000_000i64;
        let l = Limit {
            label: "Weekly (7-day)".into(),
            percent: Some(0.3),
            resets_at: fmt_rfc3339(now - 86_400), // reset already happened
        };
        let p = pace(&l, now).unwrap();
        assert!((0.0..=1.0).contains(&p.elapsed));
    }

    #[test]
    fn window_seconds_reads_both_label_shapes() {
        assert_eq!(window_seconds("Session (5-hour)"), Some(5 * 3600));
        assert_eq!(window_seconds("Weekly (7-day)"), Some(7 * 86_400));
        assert_eq!(window_seconds("Weekly"), Some(7 * 86_400)); // Grok's shape
        assert_eq!(window_seconds("Fable Weekly"), Some(7 * 86_400));
        assert_eq!(window_seconds("Prepaid"), None);
    }

    #[test]
    fn reset_credits_parse_and_stay_unknown_when_absent() {
        let r = parse(
            r#"{"id":"codex","resetCredits":{"available":3,"nextExpiresAt":"2026-12-12T18:26:40+00:00"}}"#,
        );
        assert_eq!(
            r.reset_credits,
            Some(ResetCredits {
                available: 3,
                next_expires_at: Some("2026-12-12T18:26:40+00:00".into()),
            })
        );
        // A listed zero is a zero; it has no expiry to name.
        let r = parse(r#"{"id":"codex","resetCredits":{"available":0}}"#);
        assert_eq!(
            r.reset_credits,
            Some(ResetCredits {
                available: 0,
                next_expires_at: None,
            })
        );
        // No field, or a field without a count, is unknown, never zero.
        assert_eq!(parse(r#"{"id":"codex"}"#).reset_credits, None);
        assert_eq!(
            parse(r#"{"id":"codex","resetCredits":{"nextExpiresAt":"x"}}"#).reset_credits,
            None
        );
    }

    /// A stand-in for `codex app-server`: answers each JSON-RPC request on
    /// stdin and replays, for `account/rateLimits/read`, the result in the file
    /// `FAKE_CODEX_REPLY` names. It reaches nobody and holds no account.
    const FAKE_CODEX: &str = r#"#!/usr/bin/env python3
import json, os, sys
reply = json.load(open(os.environ["FAKE_CODEX_REPLY"]))
for line in sys.stdin:
    try:
        msg = json.loads(line)
    except Exception:
        continue
    if "id" not in msg:
        continue
    method = msg.get("method")
    if method == "account/rateLimits/read":
        result = reply
    elif method == "account/read":
        result = {"account": {"type": "chatgpt", "planType": "plus"}}
    else:
        result = {}
    sys.stdout.write(json.dumps({"id": msg["id"], "result": result}) + "\n")
    sys.stdout.flush()
"#;

    /// Run the compiled-in Codex collector against [`FAKE_CODEX`] replaying
    /// `reply`, in an empty home so the local session scans find nothing, and
    /// return what it printed.
    fn run_codex_collector(tag: &str, reply: &str) -> Value {
        run_codex_collector_over(tag, reply, None)
    }

    /// The same, with `session` as the one session Codex has on disk.
    fn run_codex_collector_over(tag: &str, reply: &str, session: Option<&str>) -> Value {
        let root =
            std::env::temp_dir().join(format!("td-codex-usage-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        let home = root.join("home");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        if let Some(lines) = session {
            let day = home.join(".codex/sessions/2026/12/28");
            std::fs::create_dir_all(&day).unwrap();
            std::fs::write(day.join("rollout-one.jsonl"), lines).unwrap();
        }
        let fake = bin.join("codex");
        crate::testsync::write_program(&fake, FAKE_CODEX);
        let reply_path = root.join("reply.json");
        std::fs::write(&reply_path, reply).unwrap();
        let collector = root.join("omarchy-agent-usage-codex");
        let src = COLLECTORS.iter().find(|(id, _)| *id == "codex").unwrap().1;
        std::fs::write(&collector, src).unwrap();

        let out = std::process::Command::new("python3")
            .arg(&collector)
            .env_clear()
            .env(
                "PATH",
                format!("{}:/usr/local/bin:/usr/bin:/bin", bin.display()),
            )
            .env("HOME", &home)
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("FAKE_CODEX_REPLY", &reply_path)
            .stdin(std::process::Stdio::null())
            .output()
            .expect("python3 runs the Codex collector");
        let _ = std::fs::remove_dir_all(&root);
        assert!(
            out.status.success(),
            "collector failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).expect("the collector prints one JSON record")
    }

    /// Claude writes a message once for each of its blocks, and an earlier line
    /// can hold less than the last. A message counts once, for the most it said.
    #[test]
    fn a_claude_message_counts_once_for_the_most_it_said() {
        let dir = crate::testsync::Scratch::new("claude-usage");
        let line = |id: &str, out: u32| {
            serde_json::json!({
                "type": "assistant", "sessionId": "s", "timestamp": "2026-12-28T12:00:00Z",
                "message": { "id": id, "model": "claude", "usage": {
                    "input_tokens": 2, "output_tokens": out, "cache_read_input_tokens": 100 } }
            })
            .to_string()
        };
        let lines = [
            line("a", 1),
            line("a", 40),
            line("a", 40),
            line("b", 7),
            line("a", 3),
        ];
        std::fs::write(dir.join("one.jsonl"), lines.join("\n")).unwrap();
        let collector = dir.join("collector.py");
        let src = COLLECTORS.iter().find(|(id, _)| *id == "claude").unwrap().1;
        std::fs::write(&collector, src).unwrap();
        let out = std::process::Command::new("python3")
            .args([
                "-c",
                "import json,pathlib,runpy,sys; m=runpy.run_path(sys.argv[1]); \
                 print(json.dumps(m['scan_projects'](pathlib.Path(sys.argv[2]))))",
            ])
            .arg(&collector)
            .arg(dir.path())
            .output()
            .expect("python3 runs the Claude collector");
        let v: serde_json::Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stderr)));
        let model = &v["modelUsage"]["claude"];
        assert_eq!(model["outputTokens"], 47, "{v}");
        assert_eq!(model["inputTokens"], 4);
        assert_eq!(model["cacheReadInputTokens"], 200);
        assert_eq!(v["totalPrompts"], 2);
    }

    /// Issue #1657: three figures that upstream reads differently. The accounts
    /// are random and made up, since nobody here has a reply from one on
    /// unified billing; the script says what must hold of each.
    #[test]
    fn groks_and_claudes_figures_are_ones_the_vendor_gave() {
        let dir = crate::testsync::Scratch::new("usage-figures");
        let write = |id: &str| {
            let src = COLLECTORS.iter().find(|(c, _)| *c == id).unwrap().1;
            let path = dir.join(format!("{id}.py"));
            std::fs::write(&path, src).unwrap();
            path
        };
        let out = std::process::Command::new("python3")
            .arg("-c")
            .arg(include_str!(
                "../tests/fixtures/usage-collectors/grok_and_claude.py"
            ))
            .args([&write("claude"), &write("grok"), &dir.join("home")])
            .arg("4000")
            .output()
            .expect("python3 runs the collectors");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        // Every kind of account came up, so none of them passed by being absent.
        let seen: Value = serde_json::from_slice(&out.stdout).expect("a tally");
        for kind in [
            "both windows",
            "unified, no quota yet",
            "unified, monthly only",
            "unified, unknown",
            "ended and unsaid",
            "nothing used yet",
            "week unknown",
            "side bucket present",
            "fork session",
            "subagent session",
        ] {
            assert!(
                seen[kind].as_u64().is_some_and(|n| n > 20),
                "{kind}: {seen}"
            );
        }
    }

    fn labels(r: &Record) -> Vec<&str> {
        r.limits.iter().map(|l| l.label.as_str()).collect()
    }

    #[test]
    fn the_codex_collector_reads_a_model_limit_beside_the_main_one() {
        // Synthetic: no account has shown a second rateLimitsByLimitId entry
        // yet (issue 1543), so this is the recorded reply with an "Astra"
        // bucket added ahead of the general one.
        let v = run_codex_collector(
            "model",
            include_str!("../tests/fixtures/codex-usage/synthetic-model-bucket.json"),
        );
        let r = Record::from_json(&v).unwrap();
        assert_eq!(
            labels(&r),
            [
                "5h window",
                "Weekly (7-day)",
                "Astra Session (5-hour)",
                "Astra Weekly (7-day)"
            ],
            "the general bucket first, then the model's, each window once"
        );
        assert_eq!(r.tier_label, "plus");
        assert!(r.limits[2].percent.is_some_and(|p| (p - 0.42).abs() < 1e-6));
        assert!(r.limits[3].percent.is_some_and(|p| (p - 0.63).abs() < 1e-6));
        assert_eq!(r.limits[3].resets_at, "2026-12-27T15:33:40+00:00");
        // The scoped label carries its span, so its pace is read, not guessed.
        assert_eq!(window_seconds(&r.limits[2].label), Some(5 * 3600));
        assert_eq!(window_seconds(&r.limits[3].label), Some(7 * 86_400));
        // Three available of four granted; the used one's earlier expiry does
        // not count.
        assert_eq!(
            r.reset_credits,
            Some(ResetCredits {
                available: 3,
                next_expires_at: Some("2026-12-12T18:26:40+00:00".into()),
            })
        );
    }

    #[test]
    fn the_codex_collector_counts_the_main_bucket_once_and_reads_the_credits() {
        // Recorded from a Plus account on 2026-12-21 (account and credit ids
        // scrubbed): rateLimitsByLimitId holds only "codex", which mirrors
        // rateLimits, and one free reset is available.
        let v = run_codex_collector(
            "recorded",
            include_str!("../tests/fixtures/codex-usage/recorded-2026-12-21-plus.json"),
        );
        let r = Record::from_json(&v).unwrap();
        assert_eq!(labels(&r), ["5h window", "Weekly (7-day)"]);
        assert!(r.limits[1].percent.is_some_and(|p| (p - 0.07).abs() < 1e-6));
        assert_eq!(
            r.reset_credits,
            Some(ResetCredits {
                available: 1,
                next_expires_at: Some("2026-12-26T05:38:42+00:00".into()),
            })
        );
    }

    #[test]
    fn a_codex_turn_written_twice_is_counted_once() {
        // Codex writes the last turn's reading again when only its limits have
        // changed: the turn is the same and the session's total has not moved.
        let turn = |total: u64, last: u64| {
            serde_json::json!({
                "timestamp": "2026-12-28T10:00:00Z", "type": "event_msg",
                "payload": {"type": "token_count", "info": {
                    "total_token_usage": {"input_tokens": total, "output_tokens": 10},
                    "last_token_usage": {"input_tokens": last, "output_tokens": 0},
                }}
            })
            .to_string()
        };
        // The third turn is as big as the second, and is a turn of its own.
        let session = [turn(100, 100), turn(150, 50), turn(150, 50), turn(200, 50)].join("\n");
        let v = run_codex_collector_over(
            "twice",
            include_str!("../tests/fixtures/codex-usage/recorded-2026-12-21-plus.json"),
            Some(&session),
        );
        assert_eq!(v["modelUsage"]["codex"]["inputTokens"], 200);
        assert_eq!(v["totalPrompts"], 3);
    }

    #[test]
    fn codex_reset_credits_are_absent_not_zero_when_the_reply_lacks_them() {
        // An older app-server: only rateLimits, nothing about credits.
        let v = run_codex_collector(
            "legacy",
            include_str!("../tests/fixtures/codex-usage/synthetic-legacy-no-credits.json"),
        );
        assert!(v.get("resetCredits").is_none(), "{v}");
        let r = Record::from_json(&v).unwrap();
        assert_eq!(labels(&r), ["5h window", "Weekly (7-day)"]);
        assert_eq!(r.reset_credits, None);

        // Every credit spent: that zero is known, so it is published.
        let v = run_codex_collector(
            "spent",
            include_str!("../tests/fixtures/codex-usage/synthetic-credits-all-used.json"),
        );
        let r = Record::from_json(&v).unwrap();
        assert_eq!(
            r.reset_credits,
            Some(ResetCredits {
                available: 0,
                next_expires_at: None,
            })
        );
    }
}
