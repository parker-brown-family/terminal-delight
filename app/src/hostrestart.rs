//! Restarting one session's host on purpose (issue 1446).
//!
//! A release that changes something inside the session host is only in effect
//! once that host restarts, and closing every window does not restart it: a
//! host with no window keeps its terminals for about twelve hours. This is the
//! one deliberate way to end it, `terminal-delight update restart-host`. It
//! asks the host to write the session and stand down, the same request the
//! uninstaller and a protocol change already make, so the next window starts a
//! host on the installed build from that file.
//!
//! **One session, never a pattern.** The host is found by its own socket, and
//! the process answering there must be `serve --session <that key>` by its
//! command line before it is asked anything. A `pkill` pattern also ends every
//! other session's host on the machine, which is what the interim advice did.
//!
//! **It says what ends before it acts.** Without `--yes` it only prints that.

use std::path::Path;
use std::time::Duration;

use crate::hostctl::{self, HostProbe};
use crate::hostproto::{host_socket_path, window_pid_path};

/// How long the host has to save the session and let go of its socket.
const BUDGET: Duration = Duration::from_secs(10);

/// `terminal-delight update restart-host …`.
pub(crate) fn run_cli(args: &[String]) -> i32 {
    let mut named = None;
    let mut yes = false;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "restart-host" => {}
            "--yes" => yes = true,
            "--session" => match rest.next() {
                Some(key) if !key.is_empty() => named = Some(key.clone()),
                _ => {
                    eprintln!(
                        "terminal-delight update restart-host: --session needs a session name"
                    );
                    return 2;
                }
            },
            other => {
                eprintln!("terminal-delight update restart-host: unexpected argument `{other}`");
                return 2;
            }
        }
    }
    // Inside a TD pane this names the session the pane belongs to.
    let own = std::env::var("TD_SESSION").ok().filter(|s| !s.is_empty());
    let key = match named.or_else(|| own.clone()) {
        Some(key) => key,
        None => {
            let live: Vec<String> = hostctl::sockets_present()
                .into_iter()
                .filter(|k| hostctl::probe_host(k).is_live())
                .collect();
            match live.as_slice() {
                [] => {
                    println!("No session host is running, so there is nothing to restart.");
                    return 0;
                }
                [one] => one.clone(),
                many => {
                    eprintln!(
                        "terminal-delight update restart-host: hosts are running for {} sessions ({}); name one with --session <key>",
                        many.len(),
                        many.join(", ")
                    );
                    return 2;
                }
            }
        }
    };

    let socket = host_socket_path(&key);
    let panes = match hostctl::probe_at(&socket, hostctl::PROBE_BUDGET) {
        HostProbe::Live { panes, .. } => Some(panes),
        // A host from a build that speaks another protocol: exactly the host
        // an update leaves behind. It still takes this request.
        HostProbe::Skewed => None,
        HostProbe::NoSocket => {
            println!(
                "No session host is running for session '{key}', so there is nothing to restart. \
                 The next window for it starts a host from the saved session."
            );
            return 0;
        }
        HostProbe::Unresponsive => {
            eprintln!(
                "terminal-delight update restart-host: the session host for '{key}' is not answering at {}, \
                 so it cannot be asked to save the session; nothing was done",
                socket.display()
            );
            return 1;
        }
    };
    let inside = own.as_deref() == Some(key.as_str());
    println!("{}", what_ends(&key, panes, inside));
    if !yes {
        println!("Run it again with --yes to restart the host.");
        return 0;
    }

    let allow = |pid: u32| serves_session(Path::new(&format!("/proc/{pid}/cmdline")), &key);
    if let Err(e) = hostctl::close_at(&socket, BUDGET, &allow) {
        eprintln!("terminal-delight update restart-host: {e}");
        return 1;
    }
    let window = std::fs::read_to_string(window_pid_path(&key))
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
        .filter(|&pid| pid > 0 && unsafe { libc::kill(pid, 0) } == 0);
    println!("The session host for '{key}' saved the session and stopped.");
    if window.is_some() {
        println!(
            "Its window is still open with nothing behind it: close it and start Terminal Delight \
             again, and the new window starts a host from the saved session."
        );
    } else {
        println!("Start Terminal Delight to open the session again from what was saved.");
    }
    0
}

/// What ending this session's host costs, in the words printed before it runs.
pub(crate) fn what_ends(key: &str, panes: Option<usize>, inside: bool) -> String {
    let terminals = match panes {
        Some(1) => "its 1 terminal".to_string(),
        Some(n) => format!("its {n} terminals"),
        None => "every terminal in it".to_string(),
    };
    let mut said = format!(
        "Restarting the session host for '{key}' ends {terminals}: their scrollback and the \
         programs running in them. The host saves the session first, so the next window brings \
         the tabs back and resumes each agent from its saved line. An agent that was asleep \
         stays asleep."
    );
    if inside {
        said.push_str(" This terminal is in that session, so it ends too.");
    }
    said
}

/// Whether the process whose command line is at `cmdline` is the host for
/// `key`: its arguments end `serve --session <key>`. Anything else listening
/// on the socket is not asked to stop.
pub(crate) fn serves_session(cmdline: &Path, key: &str) -> bool {
    let Ok(raw) = std::fs::read(cmdline) else {
        return false;
    };
    let args: Vec<&[u8]> = raw.split(|&b| b == 0).filter(|a| !a.is_empty()).collect();
    args.len() >= 4 && args[args.len() - 3..] == [&b"serve"[..], b"--session", key.as_bytes()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmdline(name: &str, args: &[&str]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("td-hostrestart-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        let mut raw = Vec::new();
        for a in args {
            raw.extend_from_slice(a.as_bytes());
            raw.push(0);
        }
        std::fs::write(&path, raw).unwrap();
        path
    }

    #[test]
    fn only_the_host_for_the_named_session_is_asked_to_stop() {
        let ours = cmdline(
            "ours",
            &["/opt/td/terminal-delight", "serve", "--session", "1"],
        );
        let other = cmdline(
            "other",
            &["/opt/td/terminal-delight", "serve", "--session", "preview"],
        );
        let prefix = cmdline(
            "prefix",
            &["/opt/td/terminal-delight", "serve", "--session", "10"],
        );
        let window = cmdline("window", &["/opt/td/terminal-delight"]);
        let stranger = cmdline(
            "stranger",
            &["/usr/bin/socat", "unix-listen:x", "--session", "1"],
        );
        assert!(serves_session(&ours, "1"));
        assert!(!serves_session(&other, "1"), "another session's host");
        assert!(
            !serves_session(&prefix, "1"),
            "a session whose name starts the same"
        );
        assert!(!serves_session(&window, "1"), "a window");
        assert!(
            !serves_session(&stranger, "1"),
            "something else on the socket"
        );
        assert!(!serves_session(Path::new("/nonexistent/cmdline"), "1"));
    }

    #[test]
    fn the_warning_names_what_ends_before_anything_runs() {
        let said = what_ends("1", Some(3), false);
        assert!(said.contains("its 3 terminals"), "{said}");
        assert!(said.contains("scrollback"), "{said}");
        assert!(said.contains("running"), "{said}");
        assert!(said.contains("resumes each agent"), "{said}");
        assert!(!said.contains("This terminal"), "{said}");
        assert!(what_ends("1", Some(1), true).contains("its 1 terminal:"));
        assert!(what_ends("1", Some(1), true).contains("This terminal is in that session"));
        assert!(what_ends("1", None, false).contains("every terminal in it"));
    }
}
