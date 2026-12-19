//! Sizes of the writable disk and the optional swap disk, and how much of the
//! Mac's storage the disk may take.
#[cfg(target_os = "linux")]
pub use linux::{keep, limit};

/// What ext4 sets aside itself.
const LEAST_RESERVE: u64 = 4096;

/// How many free blocks ext4 must hold back, so that the disk never takes more
/// of the Mac than `limit` bytes. Its writes then fail like on a full disk,
/// before the Mac has to refuse data that Linux has already accepted.
fn reserve(total: u64, free: u64, limit: u64) -> u64 {
    let used = total.saturating_sub(free);
    let room = (limit / PAGE as u64).saturating_sub(used);
    free.saturating_sub(room).max(LEAST_RESERVE)
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{reserve, PAGE};
    use crate::sys;
    use std::{
        fs::{self, File},
        io::{self, Read},
        os::fd::AsRawFd,
        time::Duration,
    };

    const PORT: u32 = 4228;
    /// Until then the engine starts and serves its first clients undisturbed.
    const QUIET: Duration = Duration::from_secs(1);
    /// ext4 skips groups it trimmed before, so a trim with nothing new is cheap.
    const TRIM_EVERY_MS: i32 = 5_000;

    pub fn limit(mounted: &str, bytes: u64) -> io::Result<()> {
        let (total, free) = sys::blocks(mounted)?;
        let blocks = reserve(total, free, bytes);
        fs::write("/sys/fs/ext4/vdb/reserved_clusters", blocks.to_string())
    }

    /// Give blocks that were freed earlier back to the Mac.
    fn trim(mounted: &str) -> io::Result<()> {
        // _IOWR('X', 121, struct fstrim_range)
        const TRIM: libc::c_ulong = 0xc018_5879;
        let mut range = [0u64, u64::MAX, 16 * PAGE as u64];
        let root = File::open(mounted)?;
        // SAFETY: the request reads and writes three 64-bit numbers.
        sys::check(unsafe { libc::ioctl(root.as_raw_fd(), TRIM as _, &mut range) }).map(drop)
    }

    /// Runs beside the engine, so a start waits for none of this.
    pub fn keep(mounted: &str, mut bytes: Option<u64>) {
        let report = |result: io::Result<()>, what: &str| {
            if let Err(error) = result {
                eprintln!("Bolt Linux: {what}: {error}");
            }
        };
        let listener = sys::listen(PORT);
        std::thread::sleep(QUIET);
        report(trim(mounted), "returning free space");
        let Ok(listener) = listener else { return };
        loop {
            // Freed blocks return in batches: discarding each one as it is
            // freed would slow down every delete, also during a start.
            let mut ready = libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid pollfd for the duration of the call.
            match unsafe { libc::poll(&mut ready, 1, TRIM_EVERY_MS) } {
                0 => {
                    report(trim(mounted), "returning free space");
                    continue;
                }
                n if n < 0 => {
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                }
                _ => {}
            }
            let Ok(Some(mut mac)) = sys::accept(&listener) else {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            };
            let mut message = [0u8; 8];
            if mac.read_exact(&mut message).is_ok() {
                let latest = u64::from_be_bytes(message);
                if bytes.replace(latest) != Some(latest) {
                    report(limit(mounted, latest), "limiting the disk");
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
use std::{fs::File, io, os::fd::AsRawFd, path::Path};

const PAGE: usize = 4096;

/// The first page of a swap area, as mkswap writes it.
fn swap_header(bytes: u64) -> Option<[u8; PAGE]> {
    let last = u32::try_from(bytes / PAGE as u64).ok()?.checked_sub(1)?;
    let mut page = [0u8; PAGE];
    page[1024..1028].copy_from_slice(&1u32.to_le_bytes());
    page[1028..1032].copy_from_slice(&last.to_le_bytes());
    page[PAGE - 10..].copy_from_slice(b"SWAPSPACE2");
    Some(page)
}

/// The block count in an ext4 superblock, which starts 1 KiB into the disk.
fn filesystem_blocks(superblock: &[u8; 1024]) -> Option<u64> {
    let number = |at: usize| {
        let bytes = superblock[at..at + 4].try_into().unwrap_or_default();
        u64::from(u32::from_le_bytes(bytes))
    };
    let four_kib_blocks = number(24) == 2;
    let wide = number(96) & 0x80 != 0;
    let high = if wide { number(336) } else { 0 };
    (superblock[56..58] == [0x53, 0xef] && four_kib_blocks).then(|| high << 32 | number(4))
}

/// Extend the mounted filesystem when its disk has become larger.
#[cfg(target_os = "linux")]
pub fn grow(disk: &str, mounted: &str) -> io::Result<()> {
    use std::io::{Read, Seek, SeekFrom};
    // _IOW('f', 16, __u64)
    const RESIZE: libc::c_ulong = 0x4008_6610;
    let mut file = File::open(disk)?;
    let blocks = file.seek(SeekFrom::End(0))? / PAGE as u64;
    let mut superblock = [0u8; 1024];
    file.seek(SeekFrom::Start(1024))?;
    file.read_exact(&mut superblock)?;
    let current = filesystem_blocks(&superblock)
        .ok_or_else(|| io::Error::other("the disk has an unexpected filesystem"))?;
    if blocks <= current {
        return Ok(());
    }
    let root = File::open(mounted)?;
    // SAFETY: the request reads one 64-bit number.
    super::sys::check(unsafe { libc::ioctl(root.as_raw_fd(), RESIZE as _, &blocks) }).map(drop)
}

/// Use `disk` for swap if it exists.
#[cfg(target_os = "linux")]
pub fn swap(disk: &str) -> io::Result<()> {
    use std::io::{Seek, SeekFrom, Write};
    if !Path::new(disk).exists() {
        return Ok(());
    }
    let mut file = File::options().read(true).write(true).open(disk)?;
    let size = file.seek(SeekFrom::End(0))?;
    let header = swap_header(size).ok_or_else(|| io::Error::other("invalid swap disk"))?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&header)?;
    file.sync_all()?;
    drop(file);
    let path = std::ffi::CString::new(disk)?;
    // SAFETY: the path ends with zero.
    super::sys::check(unsafe { libc::swapon(path.as_ptr(), 0) }).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swap_header_describes_the_whole_disk() {
        let page = swap_header(1 << 30).unwrap();
        assert_eq!(page[1024..1032], [1, 0, 0, 0, 0xff, 0xff, 3, 0]);
        assert_eq!(&page[4086..], b"SWAPSPACE2");
        assert!(swap_header(100).is_none() && swap_header(u64::MAX).is_none());
    }

    #[test]
    fn holds_back_what_the_mac_cannot_store() {
        let gib = 1u64 << 18; // in blocks
        let bytes = |gib: u64| gib << 30;
        // 64 GiB disk with 10 in use, of which the Mac can store 15 in all.
        assert_eq!(reserve(64 * gib, 54 * gib, bytes(15)), 49 * gib);
        // Nothing more fits, also when Linux already has more than allowed.
        assert_eq!(reserve(64 * gib, 54 * gib, bytes(10)), 54 * gib);
        assert_eq!(reserve(64 * gib, 54 * gib, 0), 54 * gib);
        // A Mac with plenty of space leaves the usual reserve.
        assert_eq!(reserve(64 * gib, 54 * gib, bytes(500)), LEAST_RESERVE);
    }

    #[test]
    fn reads_the_size_of_the_filesystem() {
        let mut block = [0u8; 1024];
        assert!(filesystem_blocks(&block).is_none());
        block[56..58].copy_from_slice(&[0x53, 0xef]);
        block[24] = 2;
        block[4..8].copy_from_slice(&(1u32 << 20).to_le_bytes());
        block[336] = 1;
        assert_eq!(filesystem_blocks(&block), Some(1 << 20));
        block[96] = 0x80;
        assert_eq!(filesystem_blocks(&block), Some((1 << 32) + (1 << 20)));
    }
}
