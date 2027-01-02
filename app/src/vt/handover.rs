//! Moving a terminal from one reader to another, across processes if need be.
//!
//! A pseudoterminal is a file descriptor, and a descriptor can be sent to
//! another process over a unix socket with `SCM_RIGHTS`: the kernel installs a
//! copy in the receiver that refers to the same open terminal. That is the
//! whole mechanism by which a session host can hand its terminals to a newer
//! host and exit without ending them (issue 388; the plan is
//! `docs/plans/seamless-restart/02-handover.md`).
//!
//! This module is the first slice of that plan and nothing more: the message
//! that carries descriptors, and the shape of what a reader gives up when it
//! is told to release its terminal. The pane table, the grid and the process
//! that takes over are later slices.

use std::io::{self, IoSlice, IoSliceMut, Read};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;

use rustix::io::retry_on_intr;
use rustix::net::{
    recvmsg, sendmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags,
    SendAncillaryBuffer, SendAncillaryMessage, SendFlags,
};

/// What a terminal's reader hands over when it lets the terminal go: the
/// pseudoterminal's master side and the process that leads its session.
///
/// Holding this is holding the terminal. Dropping it closes this process's
/// copy of the master, which ends the terminal only if no other process holds
/// one, so a receiver must have its own copy before the sender drops this.
/// Dropping it never signals the program.
#[derive(Debug)]
pub struct Handover {
    pub master: OwnedFd,
    /// The session leader the terminal was started for: the shell, or the
    /// program a pane was started to run.
    pub pid: u32,
    /// The leader's pidfd, opened when it was started, so its identity
    /// travels with the terminal rather than being looked up again by a
    /// number that could by then name another process. `None` on a kernel
    /// without pidfds.
    pub pidfd: Option<OwnedFd>,
}

/// What a reader gives back when told to release its terminal.
#[derive(Debug)]
pub struct Released {
    pub handover: Handover,
    /// Input queued for the program that the reader had not yet written.
    /// It belongs to the program, so whoever takes the terminal writes it.
    pub pending_input: Vec<u8>,
    /// The reader's own channel. Anything sent to it after it let go (input,
    /// a resize, a close) waits here for whoever took the terminal rather
    /// than vanishing with the reader. Slice 2 stops the host's producers
    /// before releasing, so in a host this is empty; it is kept so that
    /// emptiness is checked rather than assumed.
    pub later: std::sync::mpsc::Receiver<super::pump::Msg>,
}

/// The most bytes a single handover message carries. A manifest names panes,
/// not their contents.
pub const MAX_MESSAGE: usize = 1 << 20;

/// The most descriptors one message carries. The kernel's own limit for one
/// `SCM_RIGHTS` message is 253; a host's pane cap is far below it.
pub const MAX_FDS: usize = 253;

/// Send `payload` with `fds` attached, as one message: a four-byte length,
/// then the payload. The descriptors travel with the first byte.
///
/// The caller keeps its own copies whatever happens here, so a receiver that
/// dies halfway costs an error and no terminal. This waits for a receiver that
/// has stopped reading unless `stream` has a write timeout.
pub fn send(stream: &UnixStream, payload: &[u8], fds: &[BorrowedFd<'_>]) -> io::Result<()> {
    if payload.len() > MAX_MESSAGE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a handover message is larger than the limit",
        ));
    }
    if fds.len() > MAX_FDS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a handover message carries more descriptors than one message can",
        ));
    }
    let len = (payload.len() as u32).to_le_bytes();
    let mut space = vec![MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(fds.len().max(1)))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if !fds.is_empty() && !control.push(SendAncillaryMessage::ScmRights(fds)) {
        return Err(io::Error::other(
            "the descriptors did not fit their control buffer",
        ));
    }
    let mut sent = retry_on_intr(|| {
        sendmsg(
            stream.as_fd(),
            &[IoSlice::new(&len), IoSlice::new(payload)],
            &mut control,
            SendFlags::NOSIGNAL,
        )
    })?;
    if sent == 0 {
        return Err(io::ErrorKind::WriteZero.into());
    }
    // The descriptors went with the first byte. Anything the kernel did not
    // take in that call follows as plain bytes, still without the signal that
    // would end a process whose receiver has gone.
    let whole: Vec<u8> = len.iter().chain(payload).copied().collect();
    while sent < whole.len() {
        match retry_on_intr(|| rustix::net::send(stream, &whole[sent..], SendFlags::NOSIGNAL))? {
            0 => return Err(io::ErrorKind::WriteZero.into()),
            n => sent += n,
        }
    }
    Ok(())
}

/// Receive one message sent by [`send`]: its payload and every descriptor that
/// came with it, each now owned by this process.
///
/// A message whose descriptors did not all fit is refused rather than handed
/// back short: the kernel closes the ones it could not deliver, and a
/// handover missing a terminal must not look like one that is complete.
///
/// Only the four length bytes are read with `recvmsg`. The descriptors ride
/// on the first byte, so they arrive with it; reading no further than the
/// length means a stream socket can never hand this call the start of the
/// next message.
pub fn recv(stream: &UnixStream) -> io::Result<(Vec<u8>, Vec<OwnedFd>)> {
    let mut first = [0u8; 4];
    let mut space = vec![MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_FDS))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let got = retry_on_intr(|| {
        recvmsg(
            stream.as_fd(),
            &mut [IoSliceMut::new(&mut first)],
            &mut control,
            RecvFlags::CMSG_CLOEXEC,
        )
    })?;
    let mut fds = Vec::new();
    for message in control.drain() {
        if let RecvAncillaryMessage::ScmRights(received) = message {
            fds.extend(received);
        }
    }
    if got.flags.contains(ReturnFlags::CTRUNC) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "a handover message arrived with some of its descriptors cut off",
        ));
    }
    if got.bytes == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let mut stream = stream;
    stream.read_exact(&mut first[got.bytes..])?;
    let len = u32::from_le_bytes(first) as usize;
    if len > MAX_MESSAGE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "a handover message is larger than the limit",
        ));
    }
    let mut payload = vec![0u8; len];
    stream.read_exact(&mut payload)?;
    Ok((payload, fds))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use crate::vt::pty::{self, AdoptedPty, Options};
    use crate::vt::pump::{self, Source, Tap};
    use crate::vt::{self, Event, Listener, TermSize, WindowSize};

    struct Silent;
    impl Listener for Silent {
        fn send_event(&self, _event: Event) {}
    }

    /// Every byte the reader parsed, as the host's tee to a window sees it.
    #[derive(Clone, Default)]
    struct Heard(Arc<Mutex<Vec<u8>>>);
    impl Tap for Heard {
        fn tap(&mut self, bytes: &[u8]) {
            self.0.lock().unwrap().extend_from_slice(bytes);
        }
    }
    impl Heard {
        fn says(&self, text: &str) -> bool {
            String::from_utf8_lossy(&self.0.lock().unwrap()).contains(text)
        }
        fn wait_for(&self, text: &str) -> bool {
            let until = Instant::now() + Duration::from_secs(5);
            while Instant::now() < until {
                if self.says(text) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            false
        }
    }

    const SIZE: WindowSize = WindowSize {
        num_lines: 24,
        num_cols: 80,
        cell_width: 8,
        cell_height: 16,
    };

    /// A reader on its own thread, as a host runs one per pane.
    fn read(source: Box<dyn Source>) -> (pump::Notifier, std::thread::JoinHandle<()>, Heard) {
        read_telling(source, Arc::new(Silent))
    }

    fn read_telling(
        source: Box<dyn Source>,
        listener: Arc<dyn Listener>,
    ) -> (pump::Notifier, std::thread::JoinHandle<()>, Heard) {
        let heard = Heard::default();
        let term = vt::shared(vt::Term::new(
            TermSize::new(80, 24, 8, 16),
            Arc::new(Silent),
        ));
        let (notifier, thread) = pump::spawn(term, listener, source, Some(Box::new(heard.clone())))
            .expect("start a reader");
        (notifier, thread, heard)
    }

    /// Close a terminal and wait for its reader's own report, however long the
    /// reader takes. [`pump::Notifier::close`] stops listening after a second
    /// and answers `None`, which means not known yet; the reader goes on with
    /// the close either way, and on a stalled machine it can need longer than
    /// that. The wait ends with the reader: it answers, or it drops the
    /// request.
    fn close(reader: &pump::Notifier) -> Option<pump::CloseReport> {
        let (tx, rx) = std::sync::mpsc::channel();
        assert!(reader.send(pump::Msg::Close(tx)), "the reader had ended");
        rx.recv().ok().flatten()
    }

    /// A program that answers every line it is given, and says which process
    /// it is first, so a test can tell the same program from a new one.
    fn echoing_program() -> pty::PtySource {
        program("printf 'pid:%s\\n' $$; while read l; do printf 'got:%s\\n' \"$l\"; done")
    }

    fn program(script: &str) -> pty::PtySource {
        let _fork = crate::testsync::forks_and_locks();
        pty::spawn(
            &Options {
                shell: Some(("/bin/bash".into(), vec!["-c".into(), script.into()])),
                ..Options::default()
            },
            SIZE,
        )
        .expect("start the program")
    }

    /// Running, not merely present: a program that was killed but not yet
    /// reaped still answers `kill(pid, 0)`, and would read as alive.
    fn alive(pid: u32) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| {
                let state = stat.rsplit_once(") ")?.1.chars().next()?;
                Some(!matches!(state, 'Z' | 'X'))
            })
            .unwrap_or(false)
    }

    /// Reap the program once a test is done with it, so nothing is left behind
    /// whichever way the test went. It is this test process's child.
    fn reap(pid: u32) {
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
            libc::waitpid(pid as i32, std::ptr::null_mut(), 0);
        }
    }

    #[test]
    fn descriptors_and_their_manifest_arrive_together() {
        let (a, b) = UnixStream::pair().unwrap();
        let (r1, w1) = std::io::pipe().unwrap();
        let (r2, _w2) = std::io::pipe().unwrap();
        let manifest = br#"{"panes":[1,2]}"#;
        send(&a, manifest, &[r1.as_fd(), r2.as_fd()]).unwrap();
        let (payload, fds) = recv(&b).unwrap();
        assert_eq!(payload, manifest);
        assert_eq!(fds.len(), 2);
        // The first received descriptor is the same pipe as the first sent:
        // a byte written to its far end is read through the copy.
        drop(r1);
        let mut w1 = w1;
        std::io::Write::write_all(&mut w1, b"x").unwrap();
        let mut got = [0u8; 1];
        let mut copy = std::fs::File::from(fds.into_iter().next().unwrap());
        copy.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"x");
    }

    #[test]
    fn a_large_manifest_with_no_descriptors_arrives_whole() {
        let (a, b) = UnixStream::pair().unwrap();
        let manifest = vec![b'm'; 300_000];
        let sender = {
            let manifest = manifest.clone();
            std::thread::spawn(move || send(&a, &manifest, &[]).unwrap())
        };
        let (payload, fds) = recv(&b).unwrap();
        sender.join().unwrap();
        assert_eq!(payload, manifest);
        assert!(fds.is_empty());
    }

    #[test]
    fn two_messages_sent_back_to_back_arrive_as_two() {
        let (a, b) = UnixStream::pair().unwrap();
        let (r1, _w1) = std::io::pipe().unwrap();
        let (r2, _w2) = std::io::pipe().unwrap();
        send(&a, b"first", &[r1.as_fd()]).unwrap();
        send(&a, b"second", &[r2.as_fd()]).unwrap();
        let (one, fds_one) = recv(&b).unwrap();
        let (two, fds_two) = recv(&b).unwrap();
        assert_eq!((one.as_slice(), fds_one.len()), (&b"first"[..], 1));
        assert_eq!((two.as_slice(), fds_two.len()), (&b"second"[..], 1));
        // And with no descriptors at all, where nothing marks where the
        // first message ends but its length.
        send(&a, b"third", &[]).unwrap();
        send(&a, b"fourth", &[]).unwrap();
        assert_eq!(recv(&b).unwrap().0, b"third");
        assert_eq!(recv(&b).unwrap().0, b"fourth");
    }

    #[test]
    fn a_message_too_large_is_refused_before_anything_is_sent() {
        let (a, _b) = UnixStream::pair().unwrap();
        let err = send(&a, &vec![0u8; MAX_MESSAGE + 1], &[]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    /// A program that never stops printing numbered lines, and answers any
    /// line it is given, so a test can see every byte across the move.
    ///
    /// Echo is off, because the terminal may put what it echoes in the middle
    /// of a line being printed. The program asks whether a line is waiting
    /// rather than reading with a timeout, because bash can lose the first
    /// letter of a line that arrives as the timeout does.
    fn counting_program() -> pty::PtySource {
        program(
            "stty -echo; printf 'pid:%s\\n' $$; i=0; while :; do i=$((i+1)); printf 'n%d\\n' $i; \
             if read -t 0; then read l; printf 'got:%s\\n' \"$l\"; fi; done",
        )
    }

    /// Everything a counting program said but its numbers, for a failure to
    /// show.
    fn besides_numbers(bytes: &[u8]) -> Vec<String> {
        String::from_utf8_lossy(bytes)
            .lines()
            .filter(|line| {
                !line
                    .strip_prefix('n')
                    .is_some_and(|n| n.parse::<u64>().is_ok())
            })
            .map(String::from)
            .collect()
    }

    /// Every numbered line in `bytes`, in order.
    fn numbers(bytes: &[u8]) -> Vec<u64> {
        String::from_utf8_lossy(bytes)
            .split('\n')
            .map(|line| line.trim_end_matches('\r'))
            .filter_map(|line| line.strip_prefix('n')?.parse().ok())
            .collect()
    }

    /// Every line from the first is there once, in order.
    fn assert_unbroken(bytes: &[u8]) {
        let seen = numbers(bytes);
        let broken = seen.iter().zip(1..).find(|(got, due)| **got != *due);
        assert!(
            broken.is_none(),
            "a line was lost or repeated: got n{} where n{} was due, beside {:?}",
            broken.unwrap().0,
            broken.unwrap().1,
            besides_numbers(bytes)
        );
    }

    fn count(bytes: &[u8], needle: &str) -> usize {
        String::from_utf8_lossy(bytes).matches(needle).count()
    }

    /// Issue 388, slice 1. A program printing without pause is moved from one
    /// reader to another over a real unix socket. It is the same process
    /// before and after and never sees a hangup. Every line it printed
    /// reaches exactly one of the two readers, in order, with none lost or
    /// repeated across the seam. Input sent just before the move is answered
    /// exactly once, and the next line it is sent is answered through the new
    /// reader.
    #[test]
    fn a_terminal_moves_to_another_reader_and_its_program_never_notices() {
        let program = counting_program();
        let pid = program.child().id();
        let (old, old_thread, old_heard) = read(Box::new(program));
        assert!(
            old_heard.wait_for(&format!("pid:{pid}")),
            "the program never started"
        );
        assert!(old_heard.wait_for("n50\r"), "the program is not printing");

        // Input on its way as the release is asked for: it either reaches the
        // program through the old reader, or goes with the terminal.
        old.notify(&b"one\n"[..]);
        let released = old.release().expect("the reader lets the terminal go");
        old_thread.join().expect("the old reader ends");
        assert_eq!(released.handover.pid, pid);
        assert!(
            released.later.try_recv().is_err(),
            "nothing was sent after the release"
        );
        // The program goes on printing into the terminal while nobody reads it.
        std::thread::sleep(Duration::from_millis(50));

        // Across a socket, as it will go between two hosts: the terminal and
        // the program's pidfd. The sender's copies are dropped as soon as they
        // have gone, as an old host's would be when it exits.
        let (to_new, from_old) = UnixStream::pair().unwrap();
        let manifest = format!(r#"{{"pid":{pid}}}"#);
        let mut sent = vec![released.handover.master.as_fd()];
        sent.extend(released.handover.pidfd.as_ref().map(|fd| fd.as_fd()));
        send(&to_new, manifest.as_bytes(), &sent).unwrap();
        let pending = released.pending_input.clone();
        drop(sent);
        drop(released);
        drop(old);
        let (payload, mut fds) = recv(&from_old).unwrap();
        assert_eq!(payload, manifest.as_bytes());
        assert!(!fds.is_empty());

        assert!(alive(pid), "the program died when its old reader let go");
        let master = fds.remove(0);
        let adopted = AdoptedPty::adopt(Handover {
            master,
            pid,
            pidfd: fds.pop(),
        })
        .expect("adopt the terminal");
        let (new, new_thread, new_heard) = read(Box::new(adopted));
        if !pending.is_empty() {
            new.notify(pending);
        }
        new.notify(&b"two\n"[..]);
        let moved = new_heard.wait_for("got:two");
        let old_bytes = old_heard.0.lock().unwrap().clone();
        let last_old = numbers(&old_bytes).last().copied().unwrap_or(0);
        let carried_on = new_heard.wait_for(&format!("n{}\r", last_old + 200));
        let report = close(&new);
        new_thread.join().expect("the new reader ends");
        let ended = gone(pid);
        reap(pid);

        assert!(moved, "the program did not answer through its new reader");
        assert!(carried_on, "the program stopped printing after the move");
        let mut both = old_bytes;
        both.extend_from_slice(&new_heard.0.lock().unwrap());
        assert_unbroken(&both);
        assert_eq!(
            count(&both, "got:one"),
            1,
            "the input sent at the move: {:?}",
            besides_numbers(&both)
        );
        assert_eq!(
            count(&both, "pid:"),
            1,
            "the program started again rather than moving"
        );
        let report = report.expect("closing the adopted terminal is acknowledged");
        assert!(report.hangup_sent, "{report:?}");
        assert!(ended, "the program outlived the close: {report:?}");
    }

    /// A release nobody receives must not hand the terminal to nobody: the
    /// reader takes it back and goes on reading it.
    #[test]
    fn a_release_nobody_takes_leaves_the_terminal_with_its_reader() {
        let program = echoing_program();
        let pid = program.child().id();
        let (old, old_thread, old_heard) = read(Box::new(program));
        assert!(old_heard.wait_for(&format!("pid:{pid}")));
        let (tx, rx) = std::sync::mpsc::channel();
        drop(rx);
        assert!(old.send(pump::Msg::Release(tx)));
        old.notify(&b"still\n"[..]);
        let answered = old_heard.wait_for("got:still");
        let report = close(&old);
        old_thread.join().unwrap();
        reap(pid);
        assert!(answered, "the terminal went nowhere when nobody took it");
        assert!(
            report.is_some_and(|r| r.hangup_sent),
            "the reader no longer owned it"
        );
    }

    /// A handover staged and then abandoned drops its adopted terminal unused.
    /// That must not touch the program, which another process still holds.
    #[test]
    fn an_adopted_terminal_dropped_unused_leaves_its_program_alone() {
        let program = echoing_program();
        let pid = program.child().id();
        let (old, old_thread, old_heard) = read(Box::new(program));
        assert!(old_heard.wait_for(&format!("pid:{pid}")));
        let released = old.release().expect("released");
        old_thread.join().unwrap();
        let Handover {
            master,
            pid: led,
            pidfd,
        } = released.handover;
        let kept = master.try_clone().expect("the old host keeps its copy");
        drop(
            AdoptedPty::adopt(Handover {
                master,
                pid: led,
                pidfd,
            })
            .expect("staged"),
        );
        std::thread::sleep(Duration::from_millis(100));
        let still_alive = alive(pid);
        drop(kept);
        reap(pid);
        assert!(still_alive, "dropping an unused adoption ended the program");
    }

    /// The floor. Without a handover, a reader that stops takes its program
    /// with it, which is what replacing a host does today. Were this to pass
    /// without the release, the test above would prove nothing.
    #[test]
    fn without_a_handover_the_old_reader_takes_the_program_with_it() {
        let program = echoing_program();
        let pid = program.child().id();
        let (old, old_thread, old_heard) = read(Box::new(program));
        assert!(
            old_heard.wait_for(&format!("pid:{pid}")),
            "the program never started"
        );
        let report = close(&old).expect("closing is acknowledged");
        old_thread.join().unwrap();
        assert!(report.hangup_sent, "{report:?}");
        assert!(
            gone(pid),
            "the program outlived the reader that held it: {report:?}"
        );
    }

    #[test]
    fn a_terminal_is_adopted_only_for_the_process_that_leads_it() {
        let program = echoing_program();
        let pid = program.child().id();
        let (old, old_thread, old_heard) = read(Box::new(program));
        assert!(old_heard.wait_for(&format!("pid:{pid}")));
        let released = old.release().expect("released");
        old_thread.join().unwrap();
        let Handover { master, .. } = released.handover;
        let master_fd = master.as_raw_fd();
        // This process is not the terminal's session leader, and must not be
        // adopted as if it were: a wrong pid would aim every later signal at a
        // process that has nothing to do with the terminal.
        let wrong = AdoptedPty::adopt(Handover {
            master,
            pid: std::process::id(),
            pidfd: None,
        });
        assert!(
            wrong.is_err(),
            "fd {master_fd} was adopted for the wrong process"
        );
        reap(pid);
    }

    /// Wait for a process to stop running, without reaping it.
    fn gone(pid: u32) -> bool {
        crate::testsync::soon(|| !alive(pid))
    }

    /// The receiver is a separate process and can die with the message half
    /// read. The sender learns of it as an error, still holds the terminal,
    /// and reads on from the byte where it stopped.
    #[test]
    fn a_receiver_that_dies_halfway_costs_the_program_nothing() {
        let program = counting_program();
        let pid = program.child().id();
        let (old, old_thread, old_heard) = read(Box::new(program));
        assert!(old_heard.wait_for("n50\r"), "the program is not printing");
        let released = old.release().expect("released");
        old_thread.join().unwrap();

        let (to_new, from_old) = UnixStream::pair().unwrap();
        let receiver = std::thread::spawn(move || {
            let mut from_old = from_old;
            from_old.read_exact(&mut [0u8; 4]).unwrap();
        });
        // More than a socket holds, so the sender is still sending when the
        // receiver goes.
        let manifest = vec![b'm'; MAX_MESSAGE];
        let sent = send(&to_new, &manifest, &[released.handover.master.as_fd()]);
        receiver.join().unwrap();

        let resumed = AdoptedPty::adopt(released.handover).expect("still ours to read");
        let (new, new_thread, new_heard) = read(Box::new(resumed));
        new.notify(&b"on\n"[..]);
        let answered = new_heard.wait_for("got:on");
        new.close();
        new_thread.join().unwrap();
        reap(pid);
        assert!(
            sent.is_err(),
            "a message nobody finished reading was reported sent"
        );
        let mut both = old_heard.0.lock().unwrap().clone();
        both.extend_from_slice(&new_heard.0.lock().unwrap());
        assert!(
            answered,
            "the program did not answer after its receiver died: {:?}",
            besides_numbers(&both)
        );
        assert_unbroken(&both);
    }

    /// The sender can die halfway too. What it had sent by then is closed, not
    /// kept: a copy nobody knows about would hold a terminal open for ever.
    #[test]
    fn a_message_cut_short_leaves_no_descriptor_behind() {
        let (a, b) = UnixStream::pair().unwrap();
        let (r, w) = std::io::pipe().unwrap();
        let fds = [w.as_fd()];
        let mut space = vec![MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        assert!(control.push(SendAncillaryMessage::ScmRights(&fds)));
        let promised = 100u32.to_le_bytes();
        sendmsg(
            &a,
            &[IoSlice::new(&promised), IoSlice::new(b"cut")],
            &mut control,
            SendFlags::NOSIGNAL,
        )
        .unwrap();
        drop(a);
        assert_eq!(recv(&b).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        drop(w);
        // The pipe reports a hangup only once every copy of its far end has
        // closed. Waited for, because another test's fork may hold one briefly.
        let closed = crate::testsync::soon(|| {
            let mut poll = libc::pollfd {
                fd: r.as_raw_fd(),
                events: 0,
                revents: 0,
            };
            unsafe { libc::poll(&mut poll, 1, 0) };
            poll.revents & libc::POLLHUP != 0
        });
        assert!(closed, "the received descriptor was leaked");
    }

    /// A pseudoterminal that counts what the program's side accepted, says
    /// when it would take no more, and can refuse to be handed over.
    struct Watched {
        pty: pty::PtySource,
        refuses: bool,
        written: Arc<AtomicUsize>,
        full: Arc<AtomicBool>,
    }
    impl Source for Watched {
        fn fd(&self) -> BorrowedFd<'_> {
            self.pty.fd()
        }
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.pty.read(buf)
        }
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let wrote = self.pty.write(buf);
            match &wrote {
                Ok(n) => {
                    self.written.fetch_add(*n, SeqCst);
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    self.full.store(true, SeqCst);
                }
                Err(_) => {}
            }
            wrote
        }
        fn resize(&mut self, size: WindowSize) -> io::Result<()> {
            self.pty.resize(size)
        }
        fn child_fd(&self) -> Option<BorrowedFd<'_>> {
            self.pty.child_fd()
        }
        fn close(&mut self) -> Option<pump::CloseReport> {
            self.pty.close()
        }
        fn hand_over(&self) -> Option<Handover> {
            if self.refuses {
                return None;
            }
            self.pty.hand_over()
        }
        fn let_go(&mut self) {
            self.pty.let_go();
        }
    }

    /// A program sent more input than its terminal holds, which reads none of
    /// it until it is told to, and then writes what it read to a file.
    struct Stuffed {
        dir: std::path::PathBuf,
        input: Vec<u8>,
        pid: u32,
        written: Arc<AtomicUsize>,
        reader: (pump::Notifier, std::thread::JoinHandle<()>, Heard),
    }
    impl Stuffed {
        fn start(name: &str, refuses: bool) -> Stuffed {
            let dir = std::env::temp_dir().join(format!("td-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            // Every eight bytes differ, so a chunk lost, repeated or moved
            // anywhere changes what arrives.
            let input: Vec<u8> = (0..50_000)
                .flat_map(|n| format!("{n:07}\n").into_bytes())
                .collect();
            let at = dir.display();
            let pty = program(&format!(
                "stty raw -echo; printf ready; until [ -e '{at}/go' ]; do sleep 0.01; done; \
                 head -c {} > '{at}/got'; printf finished; sleep 30",
                input.len()
            ));
            let pid = pty.child().id();
            let (written, full) = <(Arc<AtomicUsize>, Arc<AtomicBool>)>::default();
            let reader = read(Box::new(Watched {
                pty,
                refuses,
                written: written.clone(),
                full: full.clone(),
            }));
            assert!(reader.2.wait_for("ready"), "the program never started");
            reader.0.notify(input.clone());
            assert!(
                crate::testsync::soon(|| full.load(SeqCst)),
                "the terminal took everything, so nothing was left half written"
            );
            Stuffed {
                dir,
                input,
                pid,
                written,
                reader,
            }
        }

        /// Let the program read, and say whether it finished and what it got.
        fn finish(&self, heard: &Heard) -> (bool, Vec<u8>) {
            std::fs::write(self.dir.join("go"), "").unwrap();
            let finished = heard.wait_for("finished");
            let got = std::fs::read(self.dir.join("got")).unwrap_or_default();
            let _ = std::fs::remove_dir_all(&self.dir);
            (finished, got)
        }
    }

    /// Released with a write half done: what the kernel took stays in the
    /// terminal, the rest goes with it, and the program reads the whole once.
    #[test]
    fn input_half_written_at_the_release_arrives_whole_and_once() {
        let stuffed = Stuffed::start("half-written", false);
        let released = stuffed.reader.0.release().expect("released");
        let written = stuffed.written.load(SeqCst);
        let pending = released.pending_input.len();
        let adopted = AdoptedPty::adopt(released.handover).expect("adopted");
        let (new, new_thread, new_heard) = read(Box::new(adopted));
        new.notify(released.pending_input);
        let (finished, got) = stuffed.finish(&new_heard);
        new.close();
        new_thread.join().unwrap();
        reap(stuffed.pid);
        assert!(
            written > 0 && pending > 0,
            "{written} written, {pending} left"
        );
        assert_eq!(written + pending, stuffed.input.len());
        assert!(finished, "the program is still waiting for its input");
        assert!(got == stuffed.input, "the input was changed by the move");
    }

    /// A source that cannot be handed over is read and written exactly as
    /// before, including input it was waiting for room to write.
    #[test]
    fn a_refused_release_leaves_input_still_on_its_way() {
        let stuffed = Stuffed::start("refused", true);
        let released = stuffed.reader.0.release();
        let (finished, got) = stuffed.finish(&stuffed.reader.2);
        stuffed.reader.0.close();
        assert!(released.is_none());
        assert!(finished, "the input stopped when the release was refused");
        assert!(got == stuffed.input, "the input was changed");
    }

    struct Endings(Mutex<std::sync::mpsc::Sender<Option<i32>>>);
    impl Listener for Endings {
        fn send_event(&self, event: Event) {
            if let Event::ChildExit(status) = event {
                let _ = self.0.lock().unwrap().send(status.code());
            }
        }
    }

    /// After a release nobody took, the reader is still the program's parent:
    /// it says how the program ended, and leaves no zombie.
    #[test]
    fn a_release_nobody_takes_still_reports_how_the_program_ended() {
        let program = program("printf ready; read l; exit 7");
        let pid = program.child().id();
        let (tx, endings) = std::sync::mpsc::channel();
        let (old, old_thread, heard) =
            read_telling(Box::new(program), Arc::new(Endings(Mutex::new(tx))));
        assert!(heard.wait_for("ready"));
        let (reply, nobody) = std::sync::mpsc::channel();
        drop(nobody);
        assert!(old.send(pump::Msg::Release(reply)));
        old.notify(&b"end\n"[..]);
        let ended = endings.recv_timeout(Duration::from_secs(5));
        if ended.is_err() {
            old.close();
        }
        old_thread.join().unwrap();
        assert_eq!(ended, Ok(Some(7)));
        assert!(
            !std::path::Path::new(&format!("/proc/{pid}")).exists(),
            "the program was left unreaped"
        );
    }

    /// A program can end while no reader has it. What it wrote last is read
    /// by whoever adopts the terminal, whether or not its parent has reaped it
    /// by then, and then the new reader ends as any reader does.
    #[test]
    fn a_program_that_ends_while_moving_is_read_to_its_last_word() {
        for reaped in [false, true] {
            let program = program("printf ready; read l; printf 'last words'");
            let pid = program.child().id();
            let (old, old_thread, heard) = read(Box::new(program));
            assert!(heard.wait_for("ready"));
            let released = old.release().expect("released");
            old_thread.join().unwrap();
            let master = std::fs::File::from(released.handover.master.try_clone().unwrap());
            io::Write::write_all(&mut &master, b"\n").unwrap();
            assert!(gone(pid), "the program did not end");
            let wait = || unsafe { libc::waitpid(pid as i32, std::ptr::null_mut(), 0) };
            if reaped {
                assert_eq!(wait(), pid as i32);
            }
            let adopted = AdoptedPty::adopt(released.handover);
            if !reaped {
                wait();
            }
            let (new, new_thread, new_heard) = read(Box::new(adopted.expect("adopted")));
            let said = new_heard.wait_for("last words");
            let ended = crate::testsync::soon(|| new_thread.is_finished());
            new.close();
            assert!(said, "its last output was lost (reaped: {reaped})");
            assert!(ended, "its reader never ended (reaped: {reaped})");
        }
    }

    /// Descriptors paired wrongly in a manifest: the terminal is right and the
    /// pidfd is another pane's. Adopted, closing this pane would end that one.
    #[test]
    fn a_terminal_is_not_adopted_with_another_programs_pidfd() {
        let (one, other) = (echoing_program(), echoing_program());
        let (pid, other_pid) = (one.child().id(), other.child().id());
        let mixed = Handover {
            pidfd: other.hand_over().unwrap().pidfd,
            ..one.hand_over().unwrap()
        };
        assert_eq!(mixed.pid, pid);
        assert!(mixed.pidfd.is_some());
        let refused = AdoptedPty::adopt(mixed).is_err();
        assert!(refused, "closing {pid} would have signalled {other_pid}");
        assert!(alive(pid) && alive(other_pid));
    }

    /// Closing an adopted terminal reaches what closing an owned one does: a
    /// job in its own process group that ignores the hangup.
    #[test]
    fn closing_an_adopted_terminal_ends_a_job_that_ignores_the_hangup() {
        let program = program(
            "set -m; trap '' HUP TERM; \
             /bin/sh -c 'trap \"\" HUP TERM; echo job:$$:; exec sleep 30' & wait",
        );
        let pid = program.child().id();
        let (old, old_thread, heard) = read(Box::new(program));
        assert!(crate::testsync::soon(|| count(
            &heard.0.lock().unwrap(),
            ":"
        ) >= 2));
        let said = String::from_utf8(heard.0.lock().unwrap().clone()).unwrap();
        let job: u32 = said.split(':').nth(1).unwrap().parse().unwrap();
        let released = old.release().expect("released");
        old_thread.join().unwrap();
        let mut adopted = AdoptedPty::adopt(released.handover).expect("adopted");
        assert!(alive(job));
        let report = adopted.close().expect("a report");
        let ended = gone(job);
        reap(pid);
        assert!(ended, "the job outlived its terminal: {report:?}");
        // The scan finished. How many had gone when the close stopped waiting
        // depends on how busy the machine is (#1379).
        assert!(report.kill_sent, "{report:?}");
        assert!(report.observed_jobs_remaining.is_some(), "{report:?}");
    }
}
