//! The cache clock: when a Claude conversation's prompt cache goes cold, and
//! how many tokens waking it would write again.
//!
//! Every call Claude Code makes re-sends the whole conversation. While the
//! provider still holds it in its prompt cache, the re-send is read back at a
//! twentieth of the input price; once the cache has expired, the next call
//! writes the whole conversation into the cache again, at twice the input
//! price, which is forty times the warm read. How long the cache lives is in
//! the transcript, call by call: the usage block of every assistant record
//! splits its cache writes into `ephemeral_1h_input_tokens` and
//! `ephemeral_5m_input_tokens`. Claude Code asks for the hour; an account in
//! usage overage drops to the API's five-minute default. A scan of 30 days of
//! transcripts on Parker's machine (2026-12-04) found 172,885 calls that
//! wrote to the cache, every one with the hour.
//!
//! So three facts come out of a transcript without guessing: when the last call
//! was, which lifetime it ran under, and how many tokens the conversation
//! holds. From those this module says warm (and for how long), cold (and since
//! when), or unmeasured. Unmeasured is never warm and never zero: a transcript
//! with no usage figures, or one whose lifetime nobody can read, says so.
//!
//! Sizes are shown in tokens, never in dollars. Parker, 2026-12-04: *"API cost
//! is not relevant. Token cost means everything."* — and *"Ŧ WIll be our
//! UNIVERSAL symbole for tokens"*. A size reads `Ŧ250k`, never `238,460`.
//!
//! Pure: no I/O, no clock of its own. `vitals` reads the transcript and hands
//! the turns here; the pane header and keep-warm ([`crate::keepwarm`]) read the
//! result against the time they are given.

use serde_json::Value;

/// The token symbol, everywhere a size or a cost in tokens is drawn.
pub const TOKEN: &str = "\u{166}";

/// How many of the newest calls a reading keeps, so a keep-warm ping's proof
/// can find the first call after the ping even when the agent made a few.
pub const RECENT: usize = 8;

/// How long a cache entry lives after the call that last read or wrote it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Life {
    /// `ephemeral_1h`: Claude Code's normal lifetime.
    Hour,
    /// `ephemeral_5m`: the API's default, which Claude Code falls back to in
    /// usage overage.
    FiveMinutes,
}

impl Life {
    pub fn ms(self) -> u64 {
        match self {
            Life::Hour => 60 * 60 * 1000,
            Life::FiveMinutes => 5 * 60 * 1000,
        }
    }

    /// The census word, and the one a person reads.
    pub fn word(self) -> &'static str {
        match self {
            Life::Hour => "1h",
            Life::FiveMinutes => "5m",
        }
    }
}

/// The lifetime one call wrote its cache entry with, read from its `usage`
/// block. `None` when it wrote nothing (a call that only read leaves the entry
/// it read at that entry's lifetime) or the transcript predates the split.
/// A call that wrote both writes the shorter one last, and the tail of the
/// conversation is what the next call has to find, so five minutes wins.
pub fn life_of(usage: &Value) -> Option<Life> {
    let split = usage.get("cache_creation")?;
    let n = |k: &str| split.get(k).and_then(Value::as_u64).unwrap_or(0);
    if n("ephemeral_5m_input_tokens") > 0 {
        Some(Life::FiveMinutes)
    } else if n("ephemeral_1h_input_tokens") > 0 {
        Some(Life::Hour)
    } else {
        None
    }
}

/// One model call, as the clock needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Call {
    /// When the call was recorded, in Unix milliseconds.
    pub at_ms: u64,
    /// The whole context it sent: input, cache writes and cache reads.
    pub holds: u64,
    /// Of that, how much it wrote into the cache. Near `holds` means the cache
    /// was cold; a sliver means it was warm.
    pub wrote: u64,
    pub life: Option<Life>,
}

/// What a transcript says about its cache, newest call last.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reading {
    /// The newest calls, oldest first, at most [`RECENT`].
    pub recent: Vec<Call>,
    /// The lifetime of the newest call that wrote one: the entry the next call
    /// will look for was written under it.
    pub life: Option<Life>,
}

impl Reading {
    /// Build a reading from every call in a transcript, oldest first.
    pub fn from_calls(calls: &[Call]) -> Self {
        let life = calls.iter().rev().find_map(|c| c.life);
        let start = calls.len().saturating_sub(RECENT);
        Self {
            recent: calls[start..].to_vec(),
            life,
        }
    }

    pub fn last(&self) -> Option<&Call> {
        self.recent.last()
    }

    /// The tokens the conversation holds now: what the next call re-sends, and
    /// what a cold wake writes again.
    pub fn holds(&self) -> Option<u64> {
        self.last().map(|c| c.holds)
    }

    /// When the cache goes (or went) cold, in Unix milliseconds.
    pub fn cold_at_ms(&self) -> Option<u64> {
        Some(self.last()?.at_ms + self.life?.ms())
    }

    pub fn state(&self, now_ms: u64) -> State {
        match self.cold_at_ms() {
            None => State::Unmeasured,
            Some(cold) if now_ms < cold => State::Warm {
                left_ms: cold - now_ms,
            },
            Some(cold) => State::Cold { since_ms: cold },
        }
    }

    /// The first call recorded at or after `after_ms`, if the transcript has
    /// caught up with it.
    pub fn first_call_since(&self, after_ms: u64) -> Option<&Call> {
        self.recent.iter().find(|c| c.at_ms >= after_ms)
    }
}

/// Warm, cold, or nobody can say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Warm { left_ms: u64 },
    Cold { since_ms: u64 },
    Unmeasured,
}

/// Whether a call found the cache warm: it wrote less than half of what it
/// sent. A cold call writes the whole conversation; a warm one writes only
/// what is new since the last call (the new turn, a reminder or two).
pub fn found_warm(call: &Call) -> bool {
    call.holds > 0 && call.wrote.saturating_mul(2) < call.holds
}

/// A token count as Parker reads it: `Ŧ250k`, `Ŧ1.2M`, `Ŧ900`.
pub fn tokens(n: u64) -> String {
    format!("{TOKEN}{}", short(n))
}

/// The number half of [`tokens`]: three significant figures at most, and a
/// whole number of thousands from ten thousand up.
pub fn short(n: u64) -> String {
    if n >= 1_000_000 {
        let m = n as f64 / 1_000_000.0;
        if m >= 10.0 {
            format!("{}M", m.round() as u64)
        } else {
            format!("{}M", trim_point(format!("{m:.1}")))
        }
    } else if n >= 10_000 {
        let k = (n as f64 / 1000.0).round() as u64;
        if k >= 1000 {
            "1M".to_string()
        } else {
            format!("{k}k")
        }
    } else if n >= 1000 {
        format!("{}k", trim_point(format!("{:.1}", n as f64 / 1000.0)))
    } else {
        n.to_string()
    }
}

fn trim_point(s: String) -> String {
    s.strip_suffix(".0").map(str::to_string).unwrap_or(s)
}

/// A span as a header has room for: `42m`, `7h52m`, `3d`.
pub fn span(ms: u64) -> String {
    let mins = ms / 60_000;
    if mins < 60 {
        format!("{}m", mins.max(1))
    } else if mins < 48 * 60 {
        match mins % 60 {
            0 => format!("{}h", mins / 60),
            m => format!("{}h{m:02}m", mins / 60),
        }
    } else {
        format!("{}d", mins / (24 * 60))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(at_ms: u64, holds: u64, wrote: u64, life: Option<Life>) -> Call {
        Call {
            at_ms,
            holds,
            wrote,
            life,
        }
    }

    #[test]
    fn the_lifetime_is_read_from_the_split_of_the_cache_writes() {
        let hour = json!({"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":934}});
        let five = json!({"cache_creation":{"ephemeral_5m_input_tokens":120,"ephemeral_1h_input_tokens":0}});
        let both = json!({"cache_creation":{"ephemeral_5m_input_tokens":3,"ephemeral_1h_input_tokens":900}});
        let read_only =
            json!({"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":0}});
        let old = json!({"cache_creation_input_tokens": 500});
        assert_eq!(life_of(&hour), Some(Life::Hour));
        assert_eq!(life_of(&five), Some(Life::FiveMinutes));
        assert_eq!(life_of(&both), Some(Life::FiveMinutes));
        assert_eq!(life_of(&read_only), None);
        assert_eq!(life_of(&old), None);
    }

    #[test]
    fn a_call_that_only_read_keeps_the_lifetime_of_the_entry_it_read() {
        let r = Reading::from_calls(&[
            call(1_000, 100_000, 90_000, Some(Life::Hour)),
            call(2_000, 101_000, 0, None),
        ]);
        assert_eq!(r.life, Some(Life::Hour));
        assert_eq!(r.cold_at_ms(), Some(2_000 + Life::Hour.ms()));
    }

    #[test]
    fn warm_until_the_lifetime_runs_out_then_cold_from_that_moment() {
        let r = Reading::from_calls(&[call(10_000, 250_000, 900, Some(Life::Hour))]);
        let cold = 10_000 + 3_600_000;
        assert_eq!(r.state(10_000), State::Warm { left_ms: 3_600_000 });
        assert_eq!(r.state(cold - 1), State::Warm { left_ms: 1 });
        assert_eq!(r.state(cold), State::Cold { since_ms: cold });
        assert_eq!(r.state(cold + 5), State::Cold { since_ms: cold });
    }

    #[test]
    fn five_minutes_is_five_minutes() {
        let r = Reading::from_calls(&[call(0, 1000, 1000, Some(Life::FiveMinutes))]);
        assert_eq!(r.state(299_999), State::Warm { left_ms: 1 });
        assert!(matches!(r.state(300_000), State::Cold { .. }));
    }

    #[test]
    fn no_lifetime_and_no_calls_are_unmeasured_not_warm_and_not_zero() {
        assert_eq!(Reading::default().state(5), State::Unmeasured);
        assert_eq!(Reading::default().holds(), None);
        let no_split = Reading::from_calls(&[call(0, 1000, 10, None)]);
        assert_eq!(no_split.state(1), State::Unmeasured);
        assert_eq!(no_split.holds(), Some(1000));
    }

    #[test]
    fn a_reading_keeps_only_the_newest_calls() {
        let calls: Vec<Call> = (0..20)
            .map(|i| call(i, 1000 + i, 0, Some(Life::Hour)))
            .collect();
        let r = Reading::from_calls(&calls);
        assert_eq!(r.recent.len(), RECENT);
        assert_eq!(r.recent.first().map(|c| c.at_ms), Some(12));
        assert_eq!(r.holds(), Some(1019));
        assert_eq!(r.first_call_since(15).map(|c| c.at_ms), Some(15));
        assert_eq!(r.first_call_since(99), None);
    }

    #[test]
    fn a_call_that_wrote_most_of_what_it_sent_found_the_cache_cold() {
        assert!(found_warm(&call(0, 251_804, 212, None)));
        assert!(!found_warm(&call(0, 250_000, 249_000, None)));
        assert!(!found_warm(&call(0, 250_000, 125_000, None)));
        assert!(found_warm(&call(0, 250_000, 124_999, None)));
        assert!(
            !found_warm(&call(0, 0, 0, None)),
            "nothing sent proves nothing"
        );
    }

    #[test]
    fn tokens_read_as_parker_reads_them() {
        assert_eq!(tokens(238_460), "\u{166}238k");
        assert_eq!(tokens(250_000), "\u{166}250k");
        assert_eq!(tokens(83_120), "\u{166}83k");
        assert_eq!(tokens(9_400), "\u{166}9.4k");
        assert_eq!(tokens(3_000), "\u{166}3k");
        assert_eq!(tokens(900), "\u{166}900");
        assert_eq!(tokens(1_234_000), "\u{166}1.2M");
        assert_eq!(tokens(999_700), "\u{166}1M");
        assert_eq!(tokens(12_600_000), "\u{166}13M");
    }

    #[test]
    fn spans_fit_a_header() {
        assert_eq!(span(42 * 60_000 + 5_000), "42m");
        assert_eq!(span(10_000), "1m");
        assert_eq!(span(7 * 3_600_000 + 52 * 60_000), "7h52m");
        assert_eq!(span(2 * 3_600_000), "2h");
        assert_eq!(span(14 * 3_600_000 + 42 * 60_000), "14h42m");
        assert_eq!(span(3 * 86_400_000), "3d");
    }
}
