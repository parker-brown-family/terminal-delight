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

/// One answer on the Agents page, named so a save can say which it changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Rest,
    RestAfter,
    Sleep,
    SleepAfterRest,
    TeamLiveMax,
}

impl Answer {
    /// The answer each slider on the Agents page sets, by the slider's index.
    pub fn of_slider(which: u8) -> Answer {
        match which {
            0 => Answer::RestAfter,
            2 => Answer::TeamLiveMax,
            _ => Answer::SleepAfterRest,
        }
    }

    /// The answer's key in `agents.toml`: its field's name in [`Prefs`].
    fn key(self) -> &'static str {
        match self {
            Answer::Rest => "rest",
            Answer::RestAfter => "rest_after_min",
            Answer::Sleep => "sleep",
            Answer::SleepAfterRest => "sleep_after_rest_min",
            Answer::TeamLiveMax => "team_live_max",
        }
    }

    /// What `p` holds for this answer, as the file would write it. `None`
    /// is nobody chose, which the file says by not having the key.
    fn value(self, p: &Prefs) -> Option<toml::Value> {
        let minutes = |n: Option<u32>| n.map(|n| toml::Value::Integer(i64::from(n)));
        match self {
            Answer::Rest => p.rest.map(toml::Value::Boolean),
            Answer::RestAfter => minutes(p.rest_after_min),
            Answer::Sleep => p.sleep.map(toml::Value::Boolean),
            Answer::SleepAfterRest => minutes(p.sleep_after_rest_min),
            Answer::TeamLiveMax => minutes(p.team_live_max),
        }
    }
}

impl Prefs {
    /// Copy the named answers from `from` and leave every other answer alone.
    fn take(&mut self, from: &Prefs, answers: &[Answer]) {
        for answer in answers {
            match answer {
                Answer::Rest => self.rest = from.rest,
                Answer::RestAfter => self.rest_after_min = from.rest_after_min,
                Answer::Sleep => self.sleep = from.sleep,
                Answer::SleepAfterRest => self.sleep_after_rest_min = from.sleep_after_rest_min,
                Answer::TeamLiveMax => self.team_live_max = from.team_live_max,
            }
        }
    }
}

/// Save the answers a person just changed, and nothing else. The file is read
/// again first and only the keys in `changed` are set in it. A window keeps
/// its own copy of these answers from when it last opened the page; writing
/// that whole copy let a window put back a count of team agents that had
/// since been changed in another window or taken away by a timer. Every
/// other key is left as the file has it, a key this build does not know
/// included, so an older window does not erase an answer a newer one added.
///
/// Returns what the window should go on showing: the file with the change in
/// it. If the write fails the change is shown and not saved, as it always was.
pub fn save_changed(mine: &Prefs, changed: &[Answer]) -> Prefs {
    save_changed_at(&config_path(), mine, changed)
}

fn save_changed_at(path: &Path, mine: &Prefs, changed: &[Answer]) -> Prefs {
    let mut table = match std::fs::read_to_string(path) {
        // No file yet: nobody has chosen anything.
        Err(_) => toml::Table::new(),
        Ok(text) => match text.parse::<toml::Table>() {
            Ok(table) => table,
            // A file that is there and does not parse has nothing safe to
            // merge into. Write this window's whole copy, as every save did
            // before, so one switch does not reset every other answer. Theirs
            // is kept beside it.
            Err(_) => {
                if let Ok(body) = toml::to_string(mine) {
                    let _ = crate::session::write_settings::<toml::Table>(path, &body);
                }
                return mine.clone();
            }
        },
    };
    for answer in changed {
        match answer.value(mine) {
            Some(value) => {
                table.insert(answer.key().to_string(), value);
            }
            None => {
                table.remove(answer.key());
            }
        }
    }
    let body = toml::to_string(&table).unwrap_or_default();
    let _ = crate::session::write_atomic(path, &body);
    // Read it the way `load` does, then make sure the change is in what the
    // window shows even where the rest of the file could not be read.
    let mut now: Prefs = toml::from_str(&body).unwrap_or_default();
    now.take(mine, changed);
    now
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_keeps_a_file_with_a_slip_in_it() {
        crate::testsync::keeps_a_slip("rest_after_min = 30 minutes\n", |path| {
            save_changed_at(path, &Prefs::default(), &[Answer::Rest]);
        });
    }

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
    /// The failure this guards against happened on paper within an hour of
    /// the count becoming a setting: a window that opened the page while the
    /// count was 20 would have written 20 back after a timer took it away,
    /// the next time anyone flipped the rest switch in that window.
    #[test]
    fn a_save_writes_the_changed_answer_and_keeps_the_rest_of_a_newer_file() {
        let path =
            std::env::temp_dir().join(format!("td-agentcfg-changed-{}.toml", std::process::id()));
        // The file as another window, or a timer, left it: no count chosen.
        std::fs::write(&path, "rest_after_min = 30\n").unwrap();
        // This window's copy is older: it still remembers a count of 20.
        let mut mine = Prefs {
            rest_after_min: Some(10),
            team_live_max: Some(20),
            ..Default::default()
        };
        mine.rest = Some(false);
        let now = save_changed_at(&path, &mine, &[Answer::Rest]);
        assert_eq!(now.rest, Some(false), "the answer that changed is written");
        assert_eq!(
            now.team_live_max, None,
            "a count the file no longer holds is not put back"
        );
        assert_eq!(
            now.rest_after_min,
            Some(30),
            "another window's newer answer is kept"
        );
        assert_eq!(
            load_from(&path),
            now,
            "what is returned is what the file says"
        );

        // And the other way: a count set elsewhere survives this window's save.
        std::fs::write(&path, "team_live_max = 32\n").unwrap();
        let stale = Prefs::default();
        let now = save_changed_at(
            &path,
            &Prefs {
                sleep: Some(false),
                ..stale
            },
            &[Answer::Sleep],
        );
        assert_eq!(now.team_live_max, Some(32));
        assert_eq!(now.sleep, Some(false));

        // The count itself is written when it is the answer that changed.
        let now = save_changed_at(
            &path,
            &Prefs {
                team_live_max: Some(12),
                ..Default::default()
            },
            &[Answer::TeamLiveMax],
        );
        assert_eq!(now.team_live_max, Some(12));
        assert_eq!(
            now.sleep,
            Some(false),
            "and the switch saved a moment ago stays"
        );
        let _ = std::fs::remove_file(&path);
    }

    /// Every answer saves its own key and only its own. With one arm of
    /// `value`, `key` or `take` deleted, or two fields swapped, the slider
    /// for that answer would stop saving and nothing else here would notice.
    #[test]
    fn each_answer_saves_its_own_key_and_no_other() {
        let all = [
            Answer::Rest,
            Answer::RestAfter,
            Answer::Sleep,
            Answer::SleepAfterRest,
            Answer::TeamLiveMax,
        ];
        let mine = Prefs {
            rest: Some(false),
            rest_after_min: Some(31),
            sleep: Some(false),
            sleep_after_rest_min: Some(47),
            team_live_max: Some(12),
        };
        for answer in all {
            let path = std::env::temp_dir().join(format!(
                "td-agentcfg-each-{}-{}.toml",
                answer.key(),
                std::process::id()
            ));
            let _ = std::fs::remove_file(&path);
            let now = save_changed_at(&path, &mine, &[answer]);
            let mut want = Prefs::default();
            want.take(&mine, &[answer]);
            assert_ne!(want, Prefs::default(), "{answer:?} copies nothing");
            assert_eq!(now, want, "{answer:?} returned more or less than itself");
            assert_eq!(
                load_from(&path),
                want,
                "{answer:?} wrote more or less than itself"
            );
            // The key is the field's own name: a `Prefs` with only this
            // answer set serialises to exactly the line the save wrote.
            assert_eq!(
                std::fs::read_to_string(&path).unwrap().trim(),
                toml::to_string(&want).unwrap().trim(),
                "{answer:?} is saved under a key the struct does not read"
            );
            let _ = std::fs::remove_file(&path);
        }
        // The five are different answers: no two copy the same field.
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                let (mut x, mut y) = (Prefs::default(), Prefs::default());
                x.take(&mine, &[*a]);
                y.take(&mine, &[*b]);
                assert_ne!(x, y, "{a:?} and {b:?} copy the same field");
            }
        }
    }

    /// A key this build does not know was written by a newer one. Dropping
    /// it on save is the fault this change set out to fix, one build later.
    #[test]
    fn a_save_keeps_a_key_this_build_does_not_know() {
        let path =
            std::env::temp_dir().join(format!("td-agentcfg-unknown-{}.toml", std::process::id()));
        std::fs::write(&path, "answer_from_a_newer_build = 7\nteam_live_max = 32\n").unwrap();
        let mine = Prefs {
            rest: Some(false),
            ..Default::default()
        };
        let now = save_changed_at(&path, &mine, &[Answer::Rest]);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("answer_from_a_newer_build = 7"), "{text}");
        assert_eq!(now.team_live_max, Some(32));
        assert_eq!(now.rest, Some(false));
        let _ = std::fs::remove_file(&path);
    }

    /// Setting an answer back to nobody-chose takes its key out of the file.
    #[test]
    fn an_answer_set_back_to_unset_leaves_the_file() {
        let path =
            std::env::temp_dir().join(format!("td-agentcfg-unset-{}.toml", std::process::id()));
        std::fs::write(&path, "rest = false\nteam_live_max = 20\n").unwrap();
        let now = save_changed_at(&path, &Prefs::default(), &[Answer::TeamLiveMax]);
        assert_eq!(now.team_live_max, None);
        assert_eq!(now.rest, Some(false));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap().trim(),
            "rest = false"
        );
        let _ = std::fs::remove_file(&path);
    }

    /// A hand edit with a typo used to cost nothing on the next save, because
    /// the window wrote its whole copy. Merging into a file that cannot be
    /// read would instead reset every answer but the one just changed.
    #[test]
    fn a_file_that_does_not_parse_is_replaced_by_the_windows_whole_copy() {
        let path =
            std::env::temp_dir().join(format!("td-agentcfg-broken-{}.toml", std::process::id()));
        std::fs::write(&path, "rest = = false\n").unwrap();
        let mine = Prefs {
            rest: Some(true),
            rest_after_min: Some(30),
            team_live_max: Some(12),
            ..Default::default()
        };
        let now = save_changed_at(&path, &mine, &[Answer::Rest]);
        assert_eq!(now, mine);
        assert_eq!(
            load_from(&path),
            mine,
            "the window's other answers were kept"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn each_slider_on_the_agents_page_saves_its_own_answer() {
        assert_eq!(Answer::of_slider(0), Answer::RestAfter);
        assert_eq!(Answer::of_slider(1), Answer::SleepAfterRest);
        assert_eq!(Answer::of_slider(2), Answer::TeamLiveMax);
    }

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
