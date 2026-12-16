//! Thin checked wrappers around the Linux calls PID 1 needs.
use std::{
    ffi::CString,
    fs::{self, File},
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::ffi::OsStrExt,
    },
    path::Path,
    time::{Duration, Instant},
};

pub const HOST: u32 = libc::VMADDR_CID_HOST;

pub fn check(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(result)
}

fn c(value: impl AsRef<Path>) -> io::Result<CString> {
    Ok(CString::new(value.as_ref().as_os_str().as_bytes())?)
}

pub fn mount(
    source: &str,
    target: &str,
    kind: &str,
    flags: libc::c_ulong,
    data: &str,
) -> io::Result<()> {
    let [source, target, kind, data] = [c(source)?, c(target)?, c(kind)?, c(data)?];
    // SAFETY: every argument is a live NUL-terminated string.
    check(unsafe {
        libc::mount(
            source.as_ptr(),
            target.as_ptr(),
            kind.as_ptr(),
            flags,
            data.as_ptr().cast(),
        )
    })
    .map_err(|error| io::Error::new(error.kind(), format!("mounting {target:?}: {error}")))?;
    Ok(())
}

pub fn remount_read_only(target: &str, flags: libc::c_ulong) -> io::Result<()> {
    mount(
        "",
        target,
        "",
        flags | libc::MS_REMOUNT | libc::MS_RDONLY,
        "",
    )
}

pub fn unmount(target: &str) -> io::Result<()> {
    let target = c(target)?;
    // SAFETY: target is a live NUL-terminated string.
    check(unsafe { libc::umount2(target.as_ptr(), 0) }).map(drop)
}

/// Insert one uncompressed module. A module that is already present is fine.
pub fn load_module(path: &Path) -> io::Result<()> {
    let file = File::open(path)?;
    // SAFETY: the descriptor is open and the parameter string is empty.
    let result =
        unsafe { libc::syscall(libc::SYS_finit_module, file.as_raw_fd(), c"".as_ptr(), 0) };
    if result == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::EEXIST) {
        return Ok(());
    }
    Err(io::Error::new(
        error.kind(),
        format!("loading {path:?}: {error}"),
    ))
}

pub fn wait_for(path: &str, limit: Duration) -> io::Result<()> {
    let until = Instant::now() + limit;
    while fs::symlink_metadata(path).is_err() {
        if Instant::now() > until {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("no {path}"),
            ));
        }
        std::thread::sleep(Duration::from_micros(200));
    }
    Ok(())
}

/// Make the mounted directory the root of this process and its children.
pub fn switch_root(root: &str) -> io::Result<()> {
    std::env::set_current_dir(root)?;
    mount(".", "/", "", libc::MS_MOVE, "")?;
    // SAFETY: the path is a constant NUL-terminated string.
    check(unsafe { libc::chroot(c".".as_ptr()) })?;
    std::env::set_current_dir("/")
}

fn vsock() -> io::Result<File> {
    // SAFETY: a successful call returns a new descriptor owned by File.
    unsafe {
        let fd = check(libc::socket(
            libc::AF_VSOCK,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC,
            0,
        ))?;
        Ok(File::from_raw_fd(fd))
    }
}

fn address(cid: u32, port: u32) -> libc::sockaddr_vm {
    // SAFETY: zero is a valid value for every field of sockaddr_vm.
    let mut address: libc::sockaddr_vm = unsafe { std::mem::zeroed() };
    address.svm_family = libc::AF_VSOCK as _;
    address.svm_cid = cid;
    address.svm_port = port;
    address
}

const ADDRESS: libc::socklen_t = std::mem::size_of::<libc::sockaddr_vm>() as _;

pub fn listen(port: u32) -> io::Result<File> {
    let socket = vsock()?;
    let address = address(libc::VMADDR_CID_ANY, port);
    // SAFETY: the address outlives both calls and has the stated size.
    unsafe {
        check(libc::bind(
            socket.as_raw_fd(),
            (&raw const address).cast(),
            ADDRESS,
        ))?;
        check(libc::listen(socket.as_raw_fd(), 128))?;
    }
    Ok(socket)
}

/// Accept one connection from the Mac. Containers share this address family,
/// so every other source is dropped.
pub fn accept(listener: &File) -> io::Result<Option<File>> {
    let mut source = address(0, 0);
    let mut size = ADDRESS;
    // SAFETY: accept4 writes at most `size` bytes and returns a new descriptor.
    let client = unsafe {
        let fd = check(libc::accept4(
            listener.as_raw_fd(),
            (&raw mut source).cast(),
            &mut size,
            libc::SOCK_CLOEXEC,
        ))?;
        File::from_raw_fd(fd)
    };
    Ok((size == ADDRESS && source.svm_cid == HOST).then_some(client))
}

pub fn connect(port: u32) -> io::Result<File> {
    let socket = vsock()?;
    let address = address(HOST, port);
    // SAFETY: the address outlives the call and has the stated size.
    check(unsafe { libc::connect(socket.as_raw_fd(), (&raw const address).cast(), ADDRESS) })?;
    Ok(socket)
}

/// Start filling the page cache and return without waiting for the disk.
pub fn read_ahead(path: &str) -> io::Result<()> {
    let file = File::open(path)?;
    let size = file.metadata()?.len() as libc::off_t;
    // SAFETY: the descriptor is open for this call, which is only a hint.
    unsafe { libc::posix_fadvise(file.as_raw_fd(), 0, size, libc::POSIX_FADV_WILLNEED) };
    Ok(())
}

/// Blocks of 4 KiB that a filesystem has for files, and how many are free.
pub fn blocks(path: &str) -> io::Result<(u64, u64)> {
    let path = std::ffi::CString::new(path)?;
    // SAFETY: statfs fills the zeroed structure.
    let mut found: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: as above, and the path ends with zero.
    check(unsafe { libc::statfs(path.as_ptr(), &mut found) })?;
    Ok((found.f_blocks, found.f_bfree))
}

/// Drain dirty files, metadata and the journal of the filesystem at `path`.
pub fn sync_filesystem(path: &str) -> io::Result<()> {
    let directory = File::open(path)?;
    // SAFETY: directory owns the descriptor until syncfs returns.
    check(unsafe { libc::syncfs(directory.as_raw_fd()) }).map(drop)
}

/// For this process, the engine and every container.
pub fn allow_open_files(usual: u64, most: u64) -> io::Result<()> {
    let limit = libc::rlimit {
        rlim_cur: usual,
        rlim_max: most,
    };
    // SAFETY: the structure is complete and lives for the call.
    check(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE as _, &limit) }).map(drop)
}

/// Modification time and size, asked from the Mac and not from a cache.
pub fn fresh_version(path: &std::ffi::CStr) -> io::Result<(i64, i64, u64)> {
    // SAFETY: statx accepts a zeroed buffer and fills it.
    let mut status: libc::statx = unsafe { std::mem::zeroed() };
    // SAFETY: the path and the buffer live for the duration of the call.
    check(unsafe {
        libc::statx(
            libc::AT_FDCWD,
            path.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW | libc::AT_STATX_FORCE_SYNC,
            libc::STATX_MTIME | libc::STATX_SIZE,
            &mut status,
        )
    })?;
    let modified = status.stx_mtime;
    Ok((modified.tv_sec, modified.tv_nsec.into(), status.stx_size))
}

pub fn set_modified(path: &std::ffi::CStr, seconds: i64, nanoseconds: i64) -> io::Result<()> {
    let time = |tv_sec, tv_nsec| libc::timespec { tv_sec, tv_nsec };
    let times = [time(0, libc::UTIME_OMIT), time(seconds, nanoseconds)];
    // SAFETY: the path and both times live for the duration of the call.
    check(unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            path.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    })
    .map(drop)
}

pub fn set_clock(nanoseconds: u64) -> io::Result<()> {
    let time = libc::timespec {
        tv_sec: (nanoseconds / 1_000_000_000) as i64,
        tv_nsec: (nanoseconds % 1_000_000_000) as i64,
    };
    // SAFETY: the time lives for the duration of the call.
    check(unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &time) }).map(drop)
}

pub fn set_link_up(name: &str) -> io::Result<()> {
    // SAFETY: the request is zeroed and the name is shorter than its field.
    unsafe {
        let socket = check(libc::socket(
            libc::AF_INET,
            libc::SOCK_DGRAM | libc::SOCK_CLOEXEC,
            0,
        ))?;
        let mut request: libc::ifreq = std::mem::zeroed();
        for (to, from) in request.ifr_name.iter_mut().zip(name.bytes().take(15)) {
            *to = from as libc::c_char;
        }
        request.ifr_ifru.ifru_flags = libc::IFF_UP as libc::c_short;
        let result = check(libc::ioctl(socket, libc::SIOCSIFFLAGS as _, &request));
        libc::close(socket);
        result.map(drop)
    }
}

/// Make the current and every later receive call on this socket return.
pub fn stop_receiving(socket: &std::net::UdpSocket) {
    // SAFETY: the descriptor stays open while `socket` is borrowed.
    unsafe { libc::shutdown(socket.as_raw_fd(), libc::SHUT_RDWR) };
}

pub fn power_off() -> ! {
    // SAFETY: plain system calls without pointers.
    unsafe {
        libc::sync();
        libc::reboot(libc::RB_POWER_OFF);
        loop {
            libc::pause();
        }
    }
}
