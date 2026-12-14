//! How idle agents rest and sleep — `~/.config/terminal-delight/agents.toml`.
//!
//! Set from the CONFIG › Agents page. Parker, 2026-10-26, on what the page is
//! for: *"this will store ALL of our agents settings"*. The same rule as
//! `launch.toml`: **every field is an `Option`, and unset means nobody chose.**
//! The shipped behaviour — rest on after ten minutes, sleep on after two hours
//! of rest — is applied where the value is used and never written in, so a
//! file can always tell a decision from a default.

use crate::agentrest::Thresholds;
use crate::team::{MAX_LIVE, MAX_LIVE_CEILING};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The shipped answers, used only where a field is unset.
pub const REST_AFTER_MIN: u32 = 10;
pub const SLEEP_AFTER_REST_MIN: u32 = 60;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    /// Idle agents rest (freeze, memory pushed out). `None` = nobody chose.
    pub rest: Option<bool>,
    /// Minutes untouched and quiet before an agent rests.
    pub rest_after_min: Option<u32>,
    /// Resting agents fall asleep (ended, conversation kept).
    pub sleep: Option<bool>,
    /// Minutes of rest before an agent sleeps.
    pub sleep_after_rest_min: Option<u32>,
    /// The most agents started by agents that may be running in one window
    /// at once (`team::decide`). `None` = nobody chose.
    pub team_live_max: Option<u32>,
}

impl Prefs {
    pub fn rest_on(&self) -> bool {
        self.rest.unwrap_or(true)
    }
    pub fn sleep_on(&self) -> bool {
        self.rest_on() && self.sleep.unwrap_or(true)
    }
    pub fn rest_after_min(&self) -> u32 {
        self.rest_after_min
            .unwrap_or(REST_AFTER_MIN)
            .clamp(1, 24 * 60)
    }
    pub fn sleep_after_rest_min(&self) -> u32 {
        self.sleep_after_rest_min
            .unwrap_or(SLEEP_AFTER_REST_MIN)
            .clamp(1, 7 * 24 * 60)
    }
    /// The count `start_team` is held to: the shipped [`MAX_LIVE`] where
    /// nobody chose, and never none and never past [`MAX_LIVE_CEILING`]
    /// whatever the file says.
    pub fn team_live_max(&self) -> usize {
        self.team_live_max.map_or(MAX_LIVE, |n| {
            usize::try_from(n)
                .unwrap_or(MAX_LIVE_CEILING)
                .clamp(1, MAX_LIVE_CEILING)
        })
    }
    pub fn thresholds(&self) -> Thresholds {
        Thresholds {
            rest_after: Duration::from_secs(u64::from(self.rest_after_min()) * 60),
            sleep_after_rest: Duration::from_secs(u64::from(self.sleep_after_rest_min()) * 60),
        }
    }
}

pub fn config_path() -> PathBuf {
    crate::instance::config_dir().join("agents.toml")
}

/// A missing or unparsable file is all unset: a typo must not switch a
/// person's agents off, or on.
pub fn load() -> Prefs {
    load_from(&config_path())
}

fn load_from(path: &Path) -> Prefs {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| toml::from_str(&s).ok())
        .unwrap_or_default()
}

/// Write the whole file. Last write wins across windows, like `launch.toml`.
pub fn save(p: &Prefs) {
    if let Ok(body) = toml::to_string(p) {
        let _ = crate::session::write_atomic(&config_path(), &body);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_absent_file_is_unset_and_resolves_to_the_shipped_answers() {
        let p = load_from(Path::new("/nonexistent/agents.toml"));
        assert_eq!(p, Prefs::default());
        assert!(p.rest_on() && p.sleep_on());
        assert_eq!(p.thresholds(), Thresholds::default());
        assert_eq!(p.team_live_max(), MAX_LIVE);
        assert_eq!(toml::to_string(&p).unwrap().trim(), "");
    }

    /// The count of team agents is a person's to choose, it round trips, and
    /// no number in the file reads as none or as more than the ceiling.
    #[test]
    fn a_chosen_count_of_team_agents_round_trips_and_stays_in_range() {
        let p = Prefs {
            team_live_max: Some(20),
            ..Default::default()
        };
        let body = toml::to_string(&p).unwrap();
        assert_eq!(body.trim(), "team_live_max = 20");
        let back: Prefs = toml::from_str(&body).unwrap();
        assert_eq!(back.team_live_max(), 20);
        let at = |n| {
            Prefs {
                team_live_max: Some(n),
                ..Default::default()
            }
            .team_live_max()
        };
        assert_eq!(at(0), 1, "the switch turns teams off, not this count");
        assert_eq!(at(1), 1);
        assert_eq!(at(64), MAX_LIVE_CEILING);
        assert_eq!(at(65), MAX_LIVE_CEILING);
        assert_eq!(at(u32::MAX), MAX_LIVE_CEILING);
        // Choosing it leaves the other answers unset.
        assert_eq!(back.rest, None);
        assert_eq!(back.thresholds(), Thresholds::default());
    }

    #[test]
    fn a_choice_round_trips_and_sleep_needs_rest() {
        let p = Prefs {
            rest: Some(false),
            sleep: Some(true),
            sleep_after_rest_min: Some(45),
            ..Default::default()
        };
        let back: Prefs = toml::from_str(&toml::to_string(&p).unwrap()).unwrap();
        assert_eq!(back, p);
        assert!(!back.sleep_on(), "nothing sleeps that cannot rest first");
        assert_eq!(
            back.thresholds().sleep_after_rest,
            Duration::from_secs(45 * 60)
        );
    }

    #[test]
    fn a_half_written_file_reads_as_unset() {
        let dir = std::env::temp_dir().join(format!("td-agentcfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("agents.toml");
        std::fs::write(&path, "rest = tr").unwrap();
        let p = load_from(&path);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(p, Prefs::default());
    }
}
