use super::*;
use std::time::{Duration, Instant};

fn stubborn() -> PtySource {
    ready("/bin/sh", "trap '' HUP TERM; printf ready; exec sleep 30")
}

fn ready(program: &str, script: &str) -> PtySource {
    let mut pty = spawn(
        &Options {
            shell: Some((program.into(), vec!["-c".into(), script.into()])),
            ..Options::default()
        },
        WindowSize {
            num_lines: 24,
            num_cols: 80,
            cell_width: 8,
            cell_height: 16,
        },
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut bytes = Vec::new();
    let mut buf = [0; 64];
    while !bytes.windows(5).any(|s| s == b"ready") {
        match pty.read(&mut buf) {
            Ok(n) => bytes.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            other => panic!("child readiness: {other:?}"),
        }
        assert!(Instant::now() < deadline, "child never became ready");
        std::thread::sleep(Duration::from_millis(5));
    }
    pty
}

/// Whether `pid`, a child of this process, is dead and collected soon. A close
/// waits 250 ms for what it killed to end and then says it has not seen it
/// (`exit_observed: false`), leaving a thread to collect it. On a machine at
/// load 70 a killed child was often not scheduled to die in that time
/// (#1620), so these tests ask for the death and not for the close's
/// patience. The children sleep for 30 s, so one never killed still fails.
fn dies_and_is_reaped(pid: u32) -> bool {
    // SAFETY: signal 0 delivers nothing; it only asks whether the pid is taken.
    crate::testsync::soon(|| unsafe { libc::kill(pid as i32, 0) } == -1)
}

#[test]
fn closing_a_stubborn_child_finishes_without_waiting_for_its_natural_exit() {
    let pty = stubborn();
    let pid = pty.child().id();
    let thread = std::thread::spawn(move || drop(pty));
    // The child would end by itself after 30 s; the close needs about half a
    // second of its own, and a busy machine stretches that.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !thread.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let finished = thread.is_finished();
    if !finished {
        // Failure cleanup only: the blocked owner still holds this unreaped child.
        unsafe {
            libc::kill(pid as i32, libc::SIGKILL);
        }
    }
    thread.join().unwrap();
    assert!(
        finished,
        "PTY cleanup waited indefinitely for a child ignoring HUP"
    );
    assert!(dies_and_is_reaped(pid), "child must be reaped");
}

#[test]
fn a_monitor_does_not_keep_a_closed_terminal_alive() {
    let mut pty = stubborn();
    let monitor = pty.monitor();
    assert!(monitor.file().is_some());
    let pid = pty.child().id();
    let report = pty.close().unwrap();
    assert!(report.kill_sent);
    assert!(dies_and_is_reaped(pid), "{report:?}");
    assert!(monitor.file().is_none());
    assert!(pty.close().is_none(), "close is idempotent");
}

#[test]
fn an_already_reaped_child_is_never_signalled() {
    let mut pty = ready("/bin/sh", "printf ready");
    let until = Instant::now() + Duration::from_secs(3);
    while pty.reap().is_none() {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(5));
    }
    let report = pty.close().unwrap();
    assert!(report.exit_observed);
    assert!(!report.hangup_sent && !report.kill_sent);
}

#[test]
fn close_reaches_a_stubborn_job_in_another_process_group() {
    let mut pty = ready("/bin/bash", "set -m; trap '' HUP TERM; /bin/sh -c 'trap \"\" HUP TERM; printf ready; exec sleep 30' & wait");
    let sid = pty.child().id() as i32;
    let scan = session_jobs(sid, Duration::from_secs(2));
    assert!(scan.error.is_none(), "{:?}", scan.error);
    let jobs = scan.held;
    assert!(!jobs.is_empty());
    assert!(jobs
        .iter()
        .any(|(pid, _)| unsafe { libc::getpgid(*pid) } != sid));
    let mut unrelated = stubborn();
    let report = pty.close().unwrap();
    // The close's own scan finished, so it knew of every job to kill: an
    // unfinished scan leaves the count unknown.
    assert!(report.kill_sent, "{report:?}");
    assert!(report.observed_jobs_remaining.is_some(), "{report:?}");
    // The close waits only briefly for what it killed to end, and on a busy
    // machine a killed process can take longer to be scheduled and die; the
    // report then says so (#1379). Wait for the deaths themselves. A job the
    // close never signalled ignores HUP and TERM and sleeps on, and fails this.
    assert!(
        crate::testsync::soon(|| jobs.iter().all(|(_, fd)| job_exited(fd) == Some(true))),
        "a job in another process group outlived the close: {report:?}"
    );
    assert!(unrelated
        .child
        .as_mut()
        .unwrap()
        .try_wait()
        .unwrap()
        .is_none());
    unrelated.close();
}

/// A busy machine does not cut a close's process scan short (#1379). The scan
/// runs at the lowest priority on one processor while four threads spin there
/// for 300 ms, so it spends most of that time waiting to be scheduled; with the
/// budget counted on the wall clock, the wait spent it and the scan gave up
/// part-way through `/proc`. The spinners stop on their own, so a machine that
/// is already busy delays the scan but cannot hold it off for long. On a
/// machine with few processes the scan can finish before the spinners take the
/// processor, and then this passes either way.
#[test]
fn a_process_scan_counts_its_own_work_not_the_wait_for_a_processor() {
    use std::sync::atomic::{AtomicBool, Ordering};
    // The processor this thread is on, so that copies of this test running at
    // once spread out rather than all crowding the first one.
    let cpu = usize::try_from(unsafe { libc::sched_getcpu() }).expect("the current processor");
    let pin = || unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_SET(cpu, &mut set);
        assert_eq!(
            libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set),
            0
        );
    };
    let done = AtomicBool::new(false);
    let until = Instant::now() + Duration::from_millis(300);
    let sid = unsafe { libc::getsid(0) };
    let scan = std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                pin();
                while !done.load(Ordering::Relaxed) && Instant::now() < until {
                    std::hint::spin_loop();
                }
            });
        }
        let scan = s
            .spawn(|| {
                pin();
                // Linux applies this to the calling thread alone.
                assert_eq!(unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 19) }, 0);
                session_jobs(sid, Duration::from_millis(100)).error
            })
            .join();
        done.store(true, Ordering::Relaxed);
        scan
    });
    assert_eq!(scan.expect("the scan thread"), None);
}

#[test]
fn dropping_notifiers_leaves_the_child_running_and_a_late_close_has_no_target() {
    let session = crate::term::spawn_program(
        crate::term::GridSize { cols: 80, rows: 24 },
        (8, 16),
        "/bin/cat",
        &[],
    )
    .unwrap();
    let monitor = session.master.clone().unwrap();
    let close = session.notifier.clone();
    let pid = session.shell_pid.expect("the child's pid");
    drop(session);
    std::thread::sleep(Duration::from_millis(25));
    assert!(
        monitor.file().is_some(),
        "a disconnected client is not a close"
    );
    let report = close
        .close()
        .expect("the owner acknowledges explicit close");
    assert!(dies_and_is_reaped(pid), "{report:?}");
    assert!(monitor.file().is_none());
    let mut replacement = stubborn();
    assert!(
        close.close().is_none(),
        "a completed channel cannot address a replacement"
    );
    assert!(replacement
        .child
        .as_mut()
        .unwrap()
        .try_wait()
        .unwrap()
        .is_none());
    replacement.close();
}
