//! Two files that begin with the same bytes, kept on disk once.
//!
//! Each save of a brief keeps the page as it was, and each page an agent hands
//! over is kept as it was then. Two versions of a page differ by a note or two
//! near the end and carry the same megabyte of pictures before it, so eight
//! copies of one page took eight times its size: 4.5 GB on one machine, of
//! which 81% was the same as the version after it (#1674).
//!
//! btrfs and XFS can point two files at the same blocks. The kernel compares
//! the bytes itself before it does, and a write to either file later goes to
//! blocks of its own, so nothing about either file changes except the space it
//! takes. Any other filesystem declines, and both files stay whole.

/// Files are shared in whole blocks of this size.
const BLOCK: usize = 4096;

/// How many bytes `a` and `b` have in common from the start, in whole blocks.
fn common(a: &[u8], b: &[u8]) -> usize {
    let (a, b) = (a.as_chunks::<BLOCK>().0, b.as_chunks::<BLOCK>().0);
    a.iter().zip(b).take_while(|(a, b)| a == b).count() * BLOCK
}

/// Keep once what the files at `one` and `other` have in common from the start.
/// `a` and `b` are what they hold. The bytes now shared, or `None` where the
/// filesystem does not share: never an error, because both files are whole
/// either way.
pub fn share(one: &std::path::Path, a: &[u8], other: &std::path::Path, b: &[u8]) -> Option<u64> {
    let len = common(a, b) as u64;
    let from = std::fs::File::open(one).ok()?;
    let to = std::fs::OpenOptions::new().write(true).open(other).ok()?;
    let mut done = 0;
    while done < len {
        // A filesystem may do less than it was asked for: btrfs, 16 MiB.
        match dedupe(&from, &to, done, len - done)? {
            0 => break,
            n => done += n,
        }
    }
    Some(done)
}

/// `FIDEDUPERANGE` for one other file: `man 2 ioctl_fideduperange`.
#[cfg(target_os = "linux")]
fn dedupe(from: &std::fs::File, to: &std::fs::File, at: u64, len: u64) -> Option<u64> {
    use std::os::fd::AsRawFd;
    #[repr(C)]
    struct Range {
        src_offset: u64,
        src_length: u64,
        dest_count: u16,
        reserved1: u16,
        reserved2: u32,
        dest_fd: i64,
        dest_offset: u64,
        bytes_deduped: u64,
        status: i32,
        reserved: u32,
    }
    const FIDEDUPERANGE: u32 = 0xC018_9436;
    let mut range = Range {
        src_offset: at,
        src_length: len,
        dest_count: 1,
        reserved1: 0,
        reserved2: 0,
        dest_fd: i64::from(to.as_raw_fd()),
        dest_offset: at,
        bytes_deduped: 0,
        status: 0,
        reserved: 0,
    };
    // SAFETY: both descriptors are open for the whole call, and `range` is the
    // kernel's header followed by the one record `dest_count` promises.
    let asked = unsafe { libc::ioctl(from.as_raw_fd(), FIDEDUPERANGE as _, &mut range) };
    // Status 1 is "the bytes differ", below 0 an error of that file's.
    (asked == 0 && range.status == 0).then_some(range.bytes_deduped)
}

#[cfg(not(target_os = "linux"))]
fn dedupe(_: &std::fs::File, _: &std::fs::File, _: u64, _: u64) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_two_versions_share_is_kept_once_and_neither_changes() {
        // Not `testsync`: two integration tests compile this file on its own.
        let dir = std::env::temp_dir().join(format!("td-shared-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pictures: Vec<u8> = (0..200_000u32).flat_map(u32::to_le_bytes).collect();
        let version = |note: &str| [pictures.as_slice(), note.as_bytes()].concat();
        let (a, b) = (version("one note"), version("one note, and another"));
        let whole = pictures.len() - pictures.len() % BLOCK;
        assert_eq!(common(&a, &b), whole);
        assert_eq!(common(&a, b"something else"), 0);

        let (one, other) = (dir.join("one"), dir.join("other"));
        std::fs::write(&one, &a).unwrap();
        std::fs::write(&other, &b).unwrap();
        for f in [&one, &other] {
            std::fs::File::open(f).unwrap().sync_all().unwrap();
        }
        // `None` on a filesystem that cannot, and all of it on one that can.
        let shared = share(&one, &a, &other, &b);
        assert!(shared.is_none_or(|n| n == whole as u64), "{shared:?}");
        assert_eq!(std::fs::read(&one).unwrap(), a);
        assert_eq!(std::fs::read(&other).unwrap(), b);
        // A write to one is its own.
        std::fs::write(&other, "gone").unwrap();
        assert_eq!(std::fs::read(&one).unwrap(), a);

        // What the caller believes the files hold is not what decides.
        std::fs::write(&other, vec![7; a.len()]).unwrap();
        assert_eq!(share(&one, &a, &other, &a), None);
        assert_eq!(std::fs::read(&other).unwrap(), vec![7; a.len()]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
