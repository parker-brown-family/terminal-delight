//! File reloads on Linux. Watch the path components so a staged directory
//! rename, a newly created parent, or a symlink swap rebinds the leaf.
use async_io::Async;
use gpui::BackgroundExecutor;
use rustix::fs::inotify::{self, CreateFlags, Reader, WatchFlags};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

struct Watch {
    fd: Async<OwnedFd>,
    // None accepts every immediate child (a directory being inventoried).
    names: HashMap<i32, Option<HashSet<OsString>>>,
}

impl Watch {
    fn new(paths: &[PathBuf]) -> io::Result<Self> {
        let fd = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)?;
        let mut names: HashMap<i32, Option<HashSet<OsString>>> = HashMap::new();
        let content = WatchFlags::CLOSE_WRITE
            | WatchFlags::CREATE
            | WatchFlags::DELETE
            | WatchFlags::MOVE
            | WatchFlags::ATTRIB
            | WatchFlags::MOVE_SELF
            | WatchFlags::DELETE_SELF;
        let inode = WatchFlags::MOVE_SELF | WatchFlags::DELETE_SELF;
        let mut add =
            |dir: &Path, name: Option<&std::ffi::OsStr>, flags: WatchFlags| -> io::Result<()> {
                match inotify::add_watch(&fd, dir, flags | WatchFlags::MASK_ADD) {
                    Ok(_) if flags == inode => {}
                    Ok(wd) => {
                        let watched = names.entry(wd).or_insert_with(|| Some(HashSet::new()));
                        match name {
                            Some(name) => {
                                if let Some(set) = watched {
                                    set.insert(name.to_owned());
                                }
                            }
                            None => *watched = None,
                        }
                    }
                    Err(rustix::io::Errno::NOENT | rustix::io::Errno::NOTDIR) => {}
                    Err(err) => return Err(err.into()),
                }
                Ok(())
            };
        for path in paths {
            let path = std::path::absolute(path)?;
            // Existing ancestors can report their own removal or move. Asking
            // for all their child events makes a write anywhere in /tmp wake
            // every window, even if userspace subsequently discards the name.
            // A symlink swap changes the directory entry, not its target inode.
            for part in path.ancestors() {
                if part == path || part.is_symlink() || !part.exists() {
                    if let (Some(dir), Some(name)) = (part.parent(), part.file_name()) {
                        add(dir, Some(name), content)?;
                    }
                }
                add(part, None, if part == path { content } else { inode })?;
            }
        }
        Ok(Self {
            fd: Async::new(fd)?,
            names,
        })
    }

    fn drain(&self) -> io::Result<()> {
        let mut buf = [MaybeUninit::uninit(); 8192];
        let mut reader = Reader::new(self.fd.get_ref(), &mut buf);
        loop {
            let event = reader.next()?;
            // Events without names include overflow and inode removal.
            if event.file_name().is_none_or(|name| {
                self.names.get(&event.wd()).is_none_or(|names| {
                    names.as_ref().is_none_or(|set| {
                        set.contains(std::ffi::OsStr::from_bytes(name.to_bytes()))
                    })
                })
            }) {
                return Ok(());
            }
        }
    }

    async fn changed(&self) -> io::Result<()> {
        self.fd.read_with(|_| self.drain()).await
    }
}

pub(crate) struct Changes(Option<Watch>);
impl Changes {
    pub(crate) fn new(paths: &[PathBuf]) -> Self {
        Self(Watch::new(paths).ok())
    }

    pub(crate) async fn wait(&self, executor: &BackgroundExecutor) {
        if let Some(watch) = &self.0 {
            // gpui's deterministic dispatcher refuses a wake from an OS thread.
            // Drive the same kernel queue with its virtual clock in view tests.
            #[cfg(test)]
            loop {
                match watch.drain() {
                    Ok(()) => return,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        executor.timer(Duration::from_millis(50)).await;
                    }
                    Err(_) => break,
                }
            }
            #[cfg(not(test))]
            if watch.changed().await.is_ok() {
                return;
            }
        }
        // Preserve live reload when the process exhausts its inotify quota.
        executor.timer(Duration::from_secs(2)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::FutureExt;

    /// Whether the watch's queue becomes readable within two seconds. A
    /// close-write event can land a moment after `write` returns, because the
    /// kernel may finish the close after the syscall does. Under the full
    /// parallel suite, sampling once with no wait missed it (the wave
    /// follower's gate on 3c2e6d63, 2026-12-01), so the test waits as the live
    /// reactor does, and asserts what the event says only once it is there.
    fn arrives(watch: &Watch) -> bool {
        use std::os::fd::AsRawFd;
        let mut fd = libc::pollfd {
            fd: watch.fd.get_ref().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one initialized pollfd; the timeout bounds the wait.
        unsafe { libc::poll(&mut fd, 1, 2000) > 0 }
    }

    /// The names on every event waiting in the queue, which this empties. An
    /// event about a watched file or directory itself carries none, and reads
    /// as "".
    fn queued(watch: &Watch) -> Vec<OsString> {
        let mut buf = [MaybeUninit::uninit(); 8192];
        let mut reader = Reader::new(watch.fd.get_ref(), &mut buf);
        let mut names = Vec::new();
        loop {
            match reader.next() {
                Ok(event) => names.push(event.file_name().map_or_else(OsString::new, |name| {
                    std::ffi::OsStr::from_bytes(name.to_bytes()).to_owned()
                })),
                Err(rustix::io::Errno::AGAIN) => return names,
                Err(err) => panic!("reading the watch: {err}"),
            }
        }
    }

    #[test]
    fn idle_file_watch_leaves_sibling_traffic_in_the_kernel() {
        let root = std::env::temp_dir().join(format!("td-watch-ancestor-{}", std::process::id()));
        let child = root.join("active");
        std::fs::create_dir_all(&child).unwrap();
        let path = child.join("skin.toml");
        std::fs::write(&path, "one").unwrap();
        let watch = Watch::new(&[path]).unwrap();
        std::fs::write(root.join("other-window"), "noise").unwrap();
        // What arrived, not whether anything did: a process another test starts
        // can hold skin.toml open for writing until it execs, and its close
        // then lands after the watch began, once by name from the folder and
        // once without from the file itself (#1625). The sibling's events are
        // queued before `write` returns if they are at all.
        let arrived = queued(&watch);
        assert!(
            !arrived.iter().any(|name| name == "other-window"),
            "ancestor delivered an unrelated child event: {arrived:?}"
        );
        std::fs::rename(&child, root.join("retired")).unwrap();
        assert!(watch.changed().now_or_never().unwrap().is_ok());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn idle_file_watch_ignores_unrelated_writes_and_observes_atomic_replacement() {
        let root = std::env::temp_dir().join(format!("td-filewatch-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("skin.toml");
        let watch = Watch::new(std::slice::from_ref(&file)).unwrap();
        let temp = root.join("editor.tmp");
        std::fs::write(&temp, "one").unwrap();
        assert!(watch.changed().now_or_never().is_none());
        std::fs::rename(&temp, &file).unwrap();
        assert!(watch.changed().now_or_never().unwrap().is_ok());
        let watch = Watch::new(std::slice::from_ref(&file)).unwrap();
        std::fs::write(&file, "two").unwrap();
        assert!(arrives(&watch), "the write's close never reached the watch");
        assert!(watch.changed().now_or_never().unwrap().is_ok());
        std::fs::remove_dir_all(root).unwrap();
    }
}
