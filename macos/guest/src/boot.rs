//! Stages from the kernel handing over control to the engine accepting work.
use crate::{account, agent, names, ports, rosetta, shares, ssh, storage, sys};
use std::{
    fs, io,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

/// Stores from before folder sharing belong to nobody.
const FORMER_ID: u32 = 65534;
const GUEST_TMP: &str = "/run/tmp";
const CGROUP: &str = "/sys/fs/cgroup/bolt";
/// This VM only runs containers, so it gets the limits their images expect and
/// the engine may open low ports and ping without extra privileges.
const SETTINGS: [(&str, &str); 6] = [
    ("net/ipv4/ip_unprivileged_port_start", "0"),
    ("net/ipv4/ping_group_range", "0 2147483647"),
    ("vm/max_map_count", "262144"),
    ("fs/inotify/max_user_watches", "1048576"),
    ("fs/inotify/max_user_instances", "8192"),
    ("kernel/dmesg_restrict", "1"),
];
const DEVICE_LIMIT: Duration = Duration::from_secs(5);
const STARTER: &str = "alpine:demo";
const SAFE: libc::c_ulong = libc::MS_NODEV | libc::MS_NOSUID;

/// The packager writes each stage in dependency order.
fn modules(stage: &str) -> io::Result<()> {
    for name in fs::read_to_string(format!("/modules/{stage}"))?.lines() {
        sys::load_module(Path::new("/modules").join(name).as_path())?;
    }
    Ok(())
}

pub fn run() -> io::Result<()> {
    sys::mount("devtmpfs", "/dev", "devtmpfs", libc::MS_NOSUID, "")?;
    sys::mount("proc", "/proc", "proc", SAFE, "")?;
    let arguments = fs::read_to_string("/proc/cmdline")?;
    let managed = arguments
        .split_ascii_whitespace()
        .any(|word| word == "bolt.managed");
    account::set(&arguments);
    // Sockets, entropy and overlays are independent of the disks.
    let services = std::thread::spawn(|| modules("services"));
    modules("disks")?;
    for disk in ["/dev/vda", "/dev/vdb"] {
        sys::wait_for(disk, DEVICE_LIMIT)?;
    }
    sys::mount("/dev/vda", "/newroot", "ext4", libc::MS_RDONLY, "")?;
    services
        .join()
        .map_err(|_| io::Error::other("loading kernel modules failed"))??;
    sys::unmount("/proc")?;
    sys::mount("/dev", "/newroot/dev", "", libc::MS_MOVE, "")?;
    release_ramdisk();
    sys::switch_root("/newroot")?;
    // Every request runs this program. Read it while the store is mounted.
    let _ = sys::read_ahead("/bin/bolt");
    if !managed {
        // One disposable VM per job. Its script owns the rest of the boot.
        return Err(Command::new("/init").exec());
    }
    let limit = arguments
        .split_ascii_whitespace()
        .find_map(|word| word.strip_prefix("bolt.disk_limit=")?.parse().ok());
    filesystems(limit)?;
    shares::mount_all(&arguments)?;
    if let Err(error) = rosetta::register(&arguments) {
        eprintln!("Bolt Linux: x86-64 images are unavailable: {error}");
    }
    import_starter()?;
    serve(limit)
}

/// Files in the initial RAM disk stay in memory until they are unlinked.
fn release_ramdisk() {
    let _ = fs::remove_dir_all("/modules");
    let _ = fs::remove_file("/init");
}

fn filesystems(limit: Option<u64>) -> io::Result<()> {
    sys::mount("proc", "/proc", "proc", SAFE | libc::MS_NOEXEC, "")?;
    sys::mount("tmpfs", "/run", "tmpfs", SAFE, "mode=755")?;
    for directory in ["/dev/pts", "/dev/shm", "/run/bolt", ssh::FOLDER, GUEST_TMP] {
        fs::create_dir_all(directory)?;
    }
    account::register()?;
    for (folder, mode) in [("/run/bolt", 0o700), (ssh::FOLDER, 0o755)] {
        account::own(folder)?;
        fs::set_permissions(folder, fs::Permissions::from_mode(mode))?;
    }
    sys::mount("tmpfs", GUEST_TMP, "tmpfs", SAFE, "mode=1777,size=240m")?;
    sys::mount(
        "devpts",
        "/dev/pts",
        "devpts",
        libc::MS_NOSUID | libc::MS_NOEXEC,
        "mode=620,ptmxmode=666",
    )?;
    sys::mount("tmpfs", "/dev/shm", "tmpfs", SAFE, "mode=1777")?;
    mapping_helpers()?;
    control_groups()?;
    sys::set_link_up("lo")?;
    fs::write(
        "/run/resolv.conf",
        format!("nameserver {}\n", names::ADDRESS),
    )?;
    for (name, value) in SETTINGS {
        fs::write(format!("/proc/sys/{name}"), value)?;
    }
    // Without nosuid, so programs like su work in read-only containers. Their
    // files belong to IDs that exist only inside containers. Unused inode
    // tables of a large disk stay sparse on the Mac. Freed blocks return in batches (storage::keep).
    sys::mount(
        "/dev/vdb",
        "/store",
        "ext4",
        libc::MS_NODEV,
        "noinit_itable,errors=remount-ro",
    )?;
    // Growing while Linux runs would add free blocks that the limit does not
    // hold back yet. A new disk already has its final size; an existing disk
    // whose size was raised grows once, here, before anything is served.
    storage::grow("/dev/vdb", "/store")?;
    if let Some(bytes) = limit {
        storage::limit("/store", bytes)?;
    }
    if let Err(error) = storage::swap("/dev/vdc") {
        eprintln!("Bolt Linux: swap is unavailable: {error}");
    }
    account::adopt("/store", FORMER_ID)
}

/// Only this directory holds programs that gain privileges. Everything else is
/// mounted without set-user-ID support or belongs to the read-only image.
fn mapping_helpers() -> io::Result<()> {
    sys::mount(
        "tmpfs",
        "/setid",
        "tmpfs",
        libc::MS_NODEV,
        "mode=755,size=4m",
    )?;
    let first = "/setid/newuidmap";
    fs::write(first, fs::read("/usr/libexec/bolt-idmap")?)?;
    fs::set_permissions(first, fs::Permissions::from_mode(0o4755))?;
    fs::hard_link(first, "/setid/newgidmap")?;
    sys::remount_read_only("/setid", libc::MS_NODEV)
}

/// Delegate one subtree to the engine account. Jobs with resource limits get
/// sibling groups of the engine's own group, which cgroup v2 requires.
fn control_groups() -> io::Result<()> {
    sys::mount("sysfs", "/sys", "sysfs", SAFE | libc::MS_NOEXEC, "")?;
    sys::mount(
        "cgroup2",
        "/sys/fs/cgroup",
        "cgroup2",
        SAFE | libc::MS_NOEXEC,
        "nsdelegate",
    )?;
    const CONTROLLERS: &str = "+cpu +cpuset +io +memory +pids";
    fs::write("/sys/fs/cgroup/cgroup.subtree_control", CONTROLLERS)?;
    let engine = format!("{CGROUP}/engine");
    fs::create_dir_all(&engine)?;
    fs::write(format!("{CGROUP}/cgroup.subtree_control"), CONTROLLERS)?;
    for group in [CGROUP, &engine] {
        account::own(group)?;
        for file in ["cgroup.procs", "cgroup.threads", "cgroup.subtree_control"] {
            account::own(format!("{group}/{file}"))?;
        }
    }
    Ok(())
}

pub fn engine() -> Command {
    let mut command = Command::new("/bin/bolt");
    command
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("HOME", GUEST_TMP)
        .env("TMPDIR", GUEST_TMP)
        .env("BOLT_HOME", "/store")
        .env("BOLT_CGROUP_PARENT", CGROUP)
        .env("BOLT_PORT_HOOK", ports::HOOK)
        .stdin(Stdio::null());
    command
}

/// The unprivileged engine also checks old disks for a missing owner index.
fn import_starter() -> io::Result<()> {
    let existing = fs::symlink_metadata(format!("/store/tags/{STARTER}")).is_ok();
    let status = engine()
        .args(["__seed", STARTER, "/alpine.tgz"])
        .uid(account::user())
        .gid(account::group())
        .stdout(Stdio::null())
        .status()?;
    if !status.success() {
        if existing {
            // Maintenance must not prevent unrelated workloads from starting.
            eprintln!("Bolt Linux: could not refresh the bundled image's ownership metadata");
            return Ok(());
        }
        return Err(io::Error::other("the bundled image could not be imported"));
    }
    sys::sync_filesystem("/store")
}

/// Run the agent as an ordinary user. PID 1 only collects exited processes.
fn serve(limit: Option<u64>) -> io::Result<()> {
    // SAFETY: this process is single-threaded again after the module thread
    // was joined, so the child may continue with ordinary Rust code.
    let agent = sys::check(unsafe { libc::fork() })?;
    if agent == 0 {
        let code = match fs::write(format!("{CGROUP}/engine/cgroup.procs"), "0")
            .and_then(|()| become_engine_user())
            .and_then(|()| agent::run())
        {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("Bolt Linux agent: {error}");
                1
            }
        };
        std::process::exit(code);
    }
    std::thread::spawn(|| {
        if let Err(error) = network() {
            eprintln!("Bolt Linux network: {error}");
        }
    });
    std::thread::spawn(clock);
    std::thread::spawn(move || storage::keep("/store", limit));
    loop {
        // SAFETY: a null status pointer is allowed.
        let exited = unsafe { libc::waitpid(-1, std::ptr::null_mut(), 0) };
        if exited == agent
            || (exited < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted)
        {
            return Ok(());
        }
    }
}

/// Ready containers do not wait for this. A lease usually takes a few
/// milliseconds, and modprobe loads any driver that is needed earlier.
fn network() -> io::Result<()> {
    let driver = Command::new("/sbin/modprobe")
        .args(["-a", "virtio_net"])
        .spawn();
    driver?;
    sys::wait_for("/sys/class/net/eth0", DEVICE_LIMIT)?;
    sys::set_link_up("eth0")?;
    Command::new("/sbin/udhcpc")
        .args([
            "-f",
            "-S",
            "-i",
            "eth0",
            "-t",
            "20",
            "-T",
            "1",
            "-A",
            "1",
            "-x",
            "hostname:bolt",
        ])
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()?;
    // Bridges, port forwarding and transparent proxies of container networks.
    Command::new("/sbin/modprobe")
        .args([
            "-a",
            "bridge",
            "veth",
            "tun",
            "nft_ct",
            "nft_nat",
            "nft_masq",
            "nft_tproxy",
            "nft_queue",
        ])
        .spawn()?;
    Ok(())
}

/// The Mac sends its time in nanoseconds after either side has slept. Only init
/// may set the clock. The guest agent has no such right.
fn clock() {
    const PORT: u32 = 4225;
    let Ok(listener) = sys::listen(PORT) else {
        return;
    };
    loop {
        let Ok(Some(mut mac)) = sys::accept(&listener) else {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        };
        let mut time = [0u8; 8];
        if std::io::Read::read_exact(&mut mac, &mut time).is_ok() {
            let _ = sys::set_clock(u64::from_be_bytes(time));
            // The Mac holds waiting clients until this byte arrives.
            let _ = std::io::Write::write_all(&mut mac, b"1");
        }
    }
}

fn become_engine_user() -> io::Result<()> {
    // Databases and search engines refuse to start with the kernel's 4096.
    sys::allow_open_files(65_536, 1_048_576)?;
    let (user, group) = (account::user(), account::group());
    // SAFETY: plain credential calls. Groups and GID must change before UID.
    unsafe {
        sys::check(libc::setsid())?;
        sys::check(libc::setgroups(0, std::ptr::null()))?;
        sys::check(libc::setresgid(group, group, group))?;
        sys::check(libc::setresuid(user, user, user))?;
    }
    Ok(())
}

/// Stop workloads before committing filesystem metadata and powering off.
pub fn shutdown() -> ! {
    // SAFETY: signalling every other process is the purpose of this call.
    unsafe { libc::kill(-1, libc::SIGTERM) };
    let until = std::time::Instant::now() + Duration::from_millis(150);
    // Leave as soon as the last process is gone instead of a fixed delay.
    while std::time::Instant::now() < until {
        // SAFETY: a null status pointer is allowed.
        if unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } < 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    // SAFETY: as above.
    unsafe { libc::kill(-1, libc::SIGKILL) };
    for _ in 0..100 {
        // SAFETY: a null status pointer is allowed.
        while unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } > 0 {}
        if sys::unmount("/store").is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    sys::power_off()
}
