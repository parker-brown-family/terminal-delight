//! A press on the desktop, told apart from a program that says it was one.
//!
//! `ctl request-tab --pressed <who>:<code>` claims that a person has just
//! pressed something outside the window, such as a card on the Do Everything
//! Strap, so asking them again would only repeat the press. Any program running
//! as this user can send those words, so the words open nothing. Two things
//! have to be true, and the window finds out both for itself:
//!
//! 1. **The desktop shell started the caller.** It is a few processes below the
//!    Omarchy shell and on the shell's terminal.
//! 2. **The shell says the press happened.** The window asks that very shell,
//!    over its own IPC, whether `<who>` made `<code>` for a press. A plugin makes
//!    one where it handles the pointer or the key, and answers yes once.
//!
//! The first alone is not enough. Omarchy's menu runs whatever command it is
//! handed over IPC, so an agent can have the shell start a caller for it (found
//! in review, 2026-12-15). It cannot have the shell say that a press happened.
//!
//! This names the caller by process, which the fence in `ctl.rs` refuses to do
//! ([`crate::ctl`]'s `is_person_acting`), and the difference is the direction it
//! fails in. The fence would have had to trust every caller it could *not*
//! place, and an agent behind a shared daemon is exactly that. Here the caller
//! must be placed and the press confirmed, and anything else gets the question
//! on screen.
//!
//! What it does not stop: a program that moves the real pointer, or that
//! rewrites the plugin. Either can answer the question on screen as well, or
//! run any command with no terminal emulator to ask.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Proof that a person pressed something in the desktop shell for this request. The field is private
/// and [`DesktopPress::of`] is the only maker, so no other code, an agent's
/// door least of all, can hold one without the check having passed.
#[derive(Debug)]
pub(crate) struct DesktopPress(());

/// The desktop shell's program and the configuration it runs. Both belong to
/// root on an Omarchy machine, so neither is a file an agent can replace.
const SHELL_EXE: &str = "/usr/bin/quickshell";
const SHELL_CONFIG: &str = "/usr/share/omarchy/shell";

/// How many processes may stand between the caller and the shell: the plugin's
/// script, and one wrapper around it, with one to spare.
const REACH: usize = 3;

/// How long the shell has to say whether the press happened. The control socket
/// answers one caller at a time, so this is a wait for everybody; only a caller
/// the shell itself started gets as far as costing it.
pub(crate) const ANSWER_WAIT: Duration = Duration::from_secs(2);

/// What a caller says was pressed: who made the code, and the code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Claim {
    who: String,
    code: String,
}

impl Claim {
    /// `<who>:<code>`, in the few characters an IPC name and a code need, so
    /// neither can be read as an option by the program it is handed to.
    pub(crate) fn parse(s: &str) -> Option<Self> {
        let (who, code) = s.split_once(':')?;
        let word = |w: &str, most: usize, more: &str| {
            w.len() <= most
                && w.starts_with(|c: char| c.is_ascii_alphanumeric())
                && w.chars()
                    .all(|c| c.is_ascii_alphanumeric() || more.contains(c))
        };
        (word(who, 64, ".-_") && code.len() >= 12 && word(code, 64, "")).then(|| Claim {
            who: who.into(),
            code: code.into(),
        })
    }
}

/// One process on the way up from the caller.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Step {
    uid: u32,
    /// The controlling terminal's device number; 0 is none.
    tty: i64,
    exe: PathBuf,
    args: Vec<String>,
}

impl Step {
    fn is_desktop_shell(&self) -> bool {
        self.exe == Path::new(SHELL_EXE)
            && self
                .args
                .windows(2)
                .any(|w| w[0] == "-p" && w[1].trim_end_matches('/') == SHELL_CONFIG)
    }
}

/// Whether `chain`, the caller first and its parents after it, was started by
/// the desktop shell of user `me`.
fn from_shell(chain: &[Step], me: u32) -> bool {
    let Some(at) = chain.iter().position(Step::is_desktop_shell) else {
        return false;
    };
    // The shell itself never calls, and a long way down from it is some program it opened, not its own script.
    (1..=REACH + 1).contains(&at)
        && chain[..=at]
            .iter()
            .all(|s| s.uid == me && s.tty == chain[at].tty)
}

/// What `/proc` says of `pid`, and its parent. `None` when any of it cannot be
/// read, which leaves the caller unplaced.
fn step_of(pid: u32) -> Option<(Step, u32)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // After the last `)`: state ppid pgrp session tty_nr …
    let mut rest = stat.rsplit_once(')')?.1.split_whitespace().skip(1);
    let ppid = rest.next()?.parse().ok()?;
    let tty = rest.nth(2)?.parse().ok()?;
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let uid = status
        .lines()
        .find_map(|l| l.strip_prefix("Uid:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    let args = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    Some((
        Step {
            uid,
            tty,
            exe: std::fs::read_link(format!("/proc/{pid}/exe")).ok()?,
            args: args
                .split(|b| *b == 0)
                .map(|a| String::from_utf8_lossy(a).into_owned())
                .collect(),
        },
        ppid,
    ))
}

/// Ask the shell running as `pid` whether the press behind `claim` happened.
fn shell_confirms(pid: u32, claim: &Claim) -> bool {
    shell_says_yes(pid, [claim.who.as_str(), "pressed", claim.code.as_str()])
}

/// Ask the shell running as `pid` one question over its own IPC: a target, a
/// function and its argument. Only a plain `yes` in time is one.
fn shell_says_yes(pid: u32, question: [&str; 3]) -> bool {
    let Ok(mut asked) = Command::new(SHELL_EXE)
        .args(["ipc", "--pid", &pid.to_string(), "call"])
        .args(question)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let until = Instant::now() + ANSWER_WAIT;
    loop {
        match asked.try_wait() {
            Ok(Some(status)) => {
                return status.success()
                    && asked.stdout.take().is_some_and(|mut out| {
                        let mut said = String::new();
                        std::io::Read::read_to_string(&mut out, &mut said).is_ok()
                            && said.trim() == "yes"
                    });
            }
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = asked.kill();
                let _ = asked.wait();
                return false;
            }
        }
    }
}

/// Proof that the process on the other end of a connection is Artifactory, the
/// page reader, as the desktop shell started it. Made only by [`Self::of`], so
/// the door that types a person's notes ([`crate::reader`]) cannot be reached
/// by code that skipped the check.
///
/// It says *which program* is calling and not that a person pressed anything:
/// the press is made in that program's own window, which neither this one nor
/// the shell can see.
#[derive(Debug)]
pub(crate) struct ReaderProcess(());

/// What Artifactory's plugin answers to in the shell's IPC, and the question:
/// `started <pid>`, which is `yes` for the process it started itself.
const READER_TARGET: &str = "artifactory";
const READER_QUESTION: &str = "started";

impl ReaderProcess {
    /// The proof, when `peer` is the shell's own child and the shell's
    /// Artifactory plugin says it started that very process.
    pub(crate) fn of(peer: Option<u32>) -> Option<Self> {
        let peer = peer?;
        let shell = DesktopPress::started_by_shell(Some(peer))?;
        let (_, parent) = step_of(peer)?;
        reader_vouched(parent, shell, || {
            shell_says_yes(shell, [READER_TARGET, READER_QUESTION, &peer.to_string()])
        })
        .then_some(ReaderProcess(()))
    }

    #[cfg(test)]
    pub(crate) fn for_test() -> Self {
        ReaderProcess(())
    }
}

/// The reader itself and nothing it started: a program it opened, such as a
/// browser showing a page's link, is the shell's grandchild.
fn reader_vouched(parent: u32, shell: u32, plugin_says: impl FnOnce() -> bool) -> bool {
    parent == shell && plugin_says()
}

impl DesktopPress {
    /// The proof, when the desktop shell started the process on the other end
    /// of a connection and says the press it claims happened. Read while the
    /// caller waits for its answer, so its pid cannot have been handed to
    /// somebody else.
    pub(crate) fn of(peer: Option<u32>, claim: &Claim) -> Option<Self> {
        let shell = Self::started_by_shell(peer)?;
        shell_confirms(shell, claim).then_some(DesktopPress(()))
    }

    /// The pid of the desktop shell that started `peer`.
    fn started_by_shell(peer: Option<u32>) -> Option<u32> {
        let mut at = peer?;
        let mut chain = Vec::new();
        while chain.len() <= REACH + 1 && at > 1 {
            let (step, parent) = step_of(at)?;
            let found = step.is_desktop_shell();
            chain.push(step);
            if found {
                break;
            }
            at = parent;
        }
        // The walk stops at the shell, so `at` is it when the chain is good.
        from_shell(&chain, unsafe { libc::getuid() }).then_some(at)
    }

    #[cfg(test)]
    pub(crate) fn for_test() -> Self {
        DesktopPress(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: u32 = 1000;

    fn step(exe: &str, args: &[&str]) -> Step {
        Step {
            uid: ME,
            tty: 0,
            exe: exe.into(),
            args: args.iter().map(|a| a.to_string()).collect(),
        }
    }
    fn caller() -> Step {
        step("/home/p/.local/bin/terminal-delight", &["terminal-delight"])
    }
    fn script() -> Step {
        step("/usr/bin/bash", &["/bin/bash", "strap-ask", "--pickup"])
    }
    fn shell() -> Step {
        step(
            SHELL_EXE,
            &["quickshell", "-n", "-p", "/usr/share/omarchy/shell"],
        )
    }

    /// The chains as they stand on an Omarchy machine (2026-12-15): the strap's
    /// script replaces itself with the caller, or stays above it.
    #[test]
    fn a_script_the_shell_started_is_from_the_shell() {
        assert!(from_shell(&[caller(), shell()], ME));
        assert!(from_shell(&[caller(), script(), shell()], ME));
    }

    /// Everybody else is asked about: an agent in a pane, an agent behind a
    /// daemon, and the shell's own connection, which no script made.
    #[test]
    fn a_caller_the_shell_did_not_start_is_not_from_the_shell() {
        let agent = step("/usr/bin/node", &["claude"]);
        let host = step("/home/p/.local/bin/terminal-delight", &["host"]);
        assert!(!from_shell(&[caller(), script(), agent.clone(), host], ME));
        assert!(!from_shell(&[caller(), agent], ME));
        assert!(!from_shell(&[caller()], ME));
        assert!(!from_shell(&[shell()], ME));
        assert!(!from_shell(&[], ME));
    }

    /// Artifactory is the shell's own child, and its plugin says so. A program
    /// Artifactory opened, and one an agent had Omarchy's menu start, are not it.
    #[test]
    fn only_the_process_the_plugin_started_is_the_reader() {
        assert!(reader_vouched(7, 7, || true));
        assert!(
            !reader_vouched(7, 7, || false),
            "the plugin did not start it"
        );
        assert!(!reader_vouched(8, 7, || panic!(
            "a grandchild is not asked about"
        )));
        // This process has a parent and no desktop shell above it.
        assert!(ReaderProcess::of(Some(std::process::id())).is_none());
        assert!(ReaderProcess::of(None).is_none());
    }

    /// An agent in a terminal window the desktop opened does descend from the
    /// shell. Its terminal is what gives it away.
    #[test]
    fn a_terminal_between_the_caller_and_the_shell_is_not_from_the_shell() {
        let on_tty = |mut s: Step| {
            s.tty = 34816;
            s
        };
        let foot = step("/usr/bin/foot", &["foot"]);
        assert!(!from_shell(
            &[on_tty(caller()), on_tty(script()), foot, shell()],
            ME
        ));
        // A caller that dropped its own tty still has its parents'.
        assert!(!from_shell(&[caller(), on_tty(script()), shell()], ME));
        // A shell restarted by hand keeps the terminal it was started from, and
        // so do its scripts; they are still its scripts.
        assert!(from_shell(
            &[on_tty(caller()), on_tty(script()), on_tty(shell())],
            ME
        ));
    }

    #[test]
    fn a_program_that_only_calls_itself_the_shell_is_not_from_the_shell() {
        let mut named = shell();
        named.exe = "/tmp/quickshell".into();
        assert!(!from_shell(&[caller(), named], ME));
        let other = step(SHELL_EXE, &["quickshell", "-p", "/home/p/evil"]);
        assert!(!from_shell(&[caller(), other], ME));
        let mut theirs = shell();
        theirs.uid = 1001;
        assert!(!from_shell(&[caller(), theirs], ME));
    }

    #[test]
    fn far_below_the_shell_is_not_from_the_shell() {
        let mut chain = vec![caller()];
        chain.extend(std::iter::repeat_n(script(), REACH));
        chain.push(shell());
        assert!(from_shell(&chain, ME), "{REACH} between is the most");
        chain.insert(1, script());
        assert!(!from_shell(&chain, ME));
    }

    /// The real reader against real processes. This test does not run under the
    /// desktop shell's reach, so it is placed, and refused.
    #[test]
    fn the_reader_places_a_live_process_and_refuses_it() {
        let me = std::process::id();
        let (step, parent) = step_of(me).expect("this process is readable");
        assert_eq!(step.uid, unsafe { libc::getuid() });
        assert_eq!(step.exe, std::env::current_exe().unwrap());
        assert_eq!(parent, std::os::unix::process::parent_id());
        let claim = Claim::parse("strap:abcdef123456").unwrap();
        assert!(DesktopPress::of(Some(me), &claim).is_none());
        assert!(
            DesktopPress::of(None, &claim).is_none(),
            "unknown is not a press"
        );
    }

    #[test]
    fn a_claim_is_a_name_and_a_code_and_nothing_that_could_be_an_option() {
        let ok = Claim::parse("brownfamilysports.strap:abcdef123456").unwrap();
        assert_eq!(ok.who, "brownfamilysports.strap");
        assert_eq!(ok.code, "abcdef123456");
        for bad in [
            "",
            "strap",
            "strap:",
            "strap:short",
            ":abcdef123456",
            "-p:abcdef123456",
            "strap:--any-display1",
            "strap:abcdef 123456",
            "strap:abcdef123456:more",
            "a/b:abcdef123456",
        ] {
            assert_eq!(Claim::parse(bad), None, "{bad}");
        }
    }

    /// Nobody home is a no, and a quick one.
    #[test]
    fn a_shell_that_is_not_there_confirms_nothing() {
        let claim = Claim::parse("strap:abcdef123456").unwrap();
        // This process is no shell, so nothing answers for it.
        assert!(!shell_confirms(std::process::id(), &claim));
    }
}
