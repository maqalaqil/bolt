//! `bolt doctor` checks each part Bolt depends on and names the command that
//! fixes a missing one. Every check uses the real mechanism in a disposable
//! child or store. Nothing here runs unless the user asks for it.
pub(crate) mod diag;
pub(crate) mod probe;
use crate::{limits::Limits, runtime::identity};
use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::{
    env,
    ffi::OsString,
    fs,
    io::{Read, Write},
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    time::Duration,
};

const MIN_FREE_MIB: u64 = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Status {
    Ok,
    /// An optional feature is unavailable. Ordinary containers still run.
    Warn,
    Fail,
}

#[derive(Debug, Serialize)]
pub(crate) struct Check {
    id: &'static str,
    status: Status,
    detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    fix: Option<String>,
}

impl Check {
    fn ok(id: &'static str, detail: impl Into<String>) -> Self {
        Self {
            id,
            status: Status::Ok,
            detail: detail.into(),
            fix: None,
        }
    }

    fn problem(
        id: &'static str,
        status: Status,
        detail: impl Into<String>,
        fix: impl Into<String>,
    ) -> Self {
        Self {
            id,
            status,
            detail: detail.into(),
            fix: Some(fix.into()),
        }
    }
}

pub(crate) fn healthy(checks: &[Check]) -> bool {
    checks.iter().all(|check| check.status != Status::Fail)
}

/// The caller is single threaded, as the namespace probes require.
pub(crate) fn checks(store: &Path) -> Vec<Check> {
    let mut checks = vec![account(), kernel(), namespaces(), overlay()];
    checks.extend([ids(), storage(store), container(), limits()]);
    checks.extend([bridge(), outbound()]);
    checks.extend([
        program(
            "registry",
            "crane",
            "pulls images from registries",
            "docs/registry.md",
        ),
        program("build", "buildctl", "builds Dockerfiles", "docs/build.md"),
        server(store),
    ]);
    checks
}

fn account() -> Check {
    // SAFETY: geteuid has no arguments or failure mode.
    match unsafe { libc::geteuid() } {
        0 => Check::problem(
            "account",
            Status::Fail,
            "running as root",
            "Run Bolt from a regular account, without sudo",
        ),
        _ => Check::ok("account", "regular account"),
    }
}

fn release() -> String {
    fs::read_to_string("/proc/sys/kernel/osrelease")
        .map_or_else(|_| "unknown".into(), |text| text.trim().into())
}

fn version(release: &str) -> Option<(u32, u32)> {
    let mut parts = release.split(|c: char| !c.is_ascii_digit());
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

fn kernel() -> Check {
    let release = release();
    let detail = format!("Linux {release} on {}", env::consts::ARCH);
    match version(&release) {
        Some(found) if found < (5, 11) => Check::problem(
            "kernel",
            Status::Fail,
            format!("{detail} has no rootless OverlayFS"),
            "Use Linux 5.12 or newer",
        ),
        Some(found) if found < (5, 12) => Check::problem(
            "kernel",
            Status::Warn,
            format!("{detail} cannot mount host directories"),
            "Use Linux 5.12 or newer for bind mounts and volumes",
        ),
        _ => Check::ok("kernel", detail),
    }
}

/// Find the host policy that blocked a namespace, most specific first.
fn namespace_fix(setting: impl Fn(&str) -> Option<u64>) -> &'static str {
    if setting("kernel/apparmor_restrict_unprivileged_userns") == Some(1) {
        "AppArmor blocks user namespaces for this program. Install the Bolt package for \
         your system, which permits only Bolt (docs/linux.md)"
    } else if setting("kernel/unprivileged_userns_clone") == Some(0) {
        "sudo sysctl kernel.unprivileged_userns_clone=1"
    } else if setting("user/max_user_namespaces") == Some(0) {
        "sudo sysctl user.max_user_namespaces=15000"
    } else {
        "Allow unprivileged user namespaces. In a container or sandbox, run Bolt on the host"
    }
}

fn setting(name: &str) -> Option<u64> {
    fs::read_to_string(Path::new("/proc/sys").join(name))
        .ok()?
        .trim()
        .parse()
        .ok()
}

fn namespaces() -> Check {
    match probe::isolated(probe::namespaces) {
        Ok(()) => Check::ok("namespaces", "unprivileged namespaces work"),
        Err(e) => Check::problem(
            "namespaces",
            Status::Fail,
            format!("{e:#}"),
            namespace_fix(setting),
        ),
    }
}

fn overlay() -> Check {
    match probe::isolated(probe::overlay) {
        Ok(()) => Check::ok("overlay", "rootless OverlayFS works"),
        Err(e) => Check::problem(
            "overlay",
            Status::Fail,
            format!("{e:#}"),
            "Load the overlay module with: sudo modprobe overlay",
        ),
    }
}

fn ids() -> Check {
    match identity::delegated() {
        Ok(()) => Check::ok("ids", "65536 subordinate UIDs and GIDs"),
        Err(e) => Check::problem(
            "ids",
            Status::Warn,
            format!("containers can only run as root: {e:#}"),
            "Install the uidmap package, then: sudo usermod --add-subuids 100000-165535 \
             --add-subgids 100000-165535 \"$USER\" (choose a range that no other account \
             has in /etc/subuid)",
        ),
    }
}

// The store may not exist yet. Its nearest existing parent has the same
// filesystem, and that is where the first import would create it.
fn existing(path: &Path) -> Option<&Path> {
    path.ancestors()
        .find(|p| !p.as_os_str().is_empty() && p.exists())
}

struct Space {
    free_mib: u64,
    network: bool,
}

fn space(path: &Path) -> Result<Space> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: path is NUL-terminated and stat is a writable statfs buffer.
    if unsafe { libc::statfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error()).context("checking the filesystem");
    }
    // SAFETY: statfs returned success and initialized the buffer.
    let stat = unsafe { stat.assume_init() };
    const NETWORK: [i128; 4] = [0x6969, 0xff53_4d42, 0xfe53_4d42, 0x0102_1997];
    Ok(Space {
        free_mib: ((stat.f_bavail as u128 * stat.f_bsize as u128) >> 20) as u64,
        network: NETWORK.contains(&i128::from(stat.f_type as u32)),
    })
}

fn storage(store: &Path) -> Check {
    let shown = store.display();
    let problem =
        |status, detail: String, fix: String| Check::problem("store", status, detail, fix);
    let Some(parent) = existing(store) else {
        return problem(
            Status::Fail,
            format!("no existing directory above {shown}"),
            "Set BOLT_HOME to an absolute path on a local disk".into(),
        );
    };
    if let Ok(meta) = store.metadata() {
        // SAFETY: geteuid has no arguments or failure mode.
        if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } {
            return problem(
                Status::Fail,
                format!("{shown} is not a directory that belongs to this account"),
                "Set BOLT_HOME to a directory of your own".into(),
            );
        }
        if meta.permissions().mode() & 0o022 != 0 {
            return problem(
                Status::Warn,
                format!("other accounts can write to {shown}"),
                format!("chmod 700 '{shown}'"),
            );
        }
    }
    let space = match space(parent) {
        Ok(space) => space,
        Err(e) => {
            return problem(
                Status::Fail,
                format!("{shown}: {e:#}"),
                "Check that the disk is mounted".into(),
            )
        }
    };
    if space.network {
        return problem(
            Status::Warn,
            format!("{shown} is on a network filesystem"),
            "Set BOLT_HOME to a directory on a local disk".into(),
        );
    }
    if space.free_mib < MIN_FREE_MIB {
        return problem(
            Status::Warn,
            format!("{shown} has {} MiB free", space.free_mib),
            "Free some disk space, or set BOLT_HOME to another disk".into(),
        );
    }
    Check::ok(
        "store",
        format!("{shown}, {} GiB free", space.free_mib >> 10),
    )
}

fn container() -> Check {
    match probe::container() {
        Ok(took) => Check::ok(
            "container",
            format!("a test container ran in {:.1} ms", took.as_secs_f64() * 1e3),
        ),
        Err(e) => Check::problem(
            "container",
            Status::Fail,
            format!("{e:#}"),
            "Fix the failed checks above first. If there are none, report it with: \
             bolt diag report",
        ),
    }
}

fn limits() -> Check {
    let limits = Limits {
        memory: Some(64 << 20),
        pids: Some(16),
        cpu_quota: Some(100_000),
        ..Limits::default()
    };
    // This creates and removes one empty group, exactly as a limited job does.
    match limits.prepare() {
        Ok(_) => Check::ok("limits", "memory, CPU and process limits work"),
        Err(e) => Check::problem(
            "limits",
            Status::Warn,
            format!("{e:#}"),
            "Use a systemd user session, or delegate a cgroup to use --memory, --cpus and \
             --pids-limit (docs/limits.md)",
        ),
    }
}

fn find(program: &str) -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH")?)
        .map(|dir| dir.join(program))
        .find(|path| {
            path.metadata()
                .is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0)
        })
}

fn program(id: &'static str, name: &str, purpose: &str, guide: &str) -> Check {
    match find(name) {
        Some(_) => Check::ok(id, format!("{name} is installed")),
        None => Check::problem(
            id,
            Status::Warn,
            format!("{name} is not on PATH. It {purpose}"),
            format!("Install {name} ({guide})"),
        ),
    }
}

fn bridge() -> Check {
    if find("ip").is_none() {
        return Check::problem(
            "bridge",
            Status::Warn,
            "ip is not on PATH. It connects services on a bridge",
            "Install the iproute2 package",
        );
    }
    match probe::isolated(probe::bridge) {
        Ok(()) => Check::ok("bridge", "bridge networks work"),
        Err(e) => Check::problem(
            "bridge",
            Status::Warn,
            format!("{e:#}"),
            "Load the modules with: sudo modprobe -a bridge veth",
        ),
    }
}

fn outbound() -> Check {
    let tun = fs::File::options()
        .read(true)
        .write(true)
        .open("/dev/net/tun");
    match tun {
        Err(e) => Check::problem(
            "outbound",
            Status::Warn,
            format!("cannot open /dev/net/tun: {e}"),
            "Load the module with: sudo modprobe tun",
        ),
        Ok(_) => program(
            "outbound",
            "slirp4netns",
            "gives containers outbound access",
            "docs/networking.md",
        ),
    }
}

fn server(store: &Path) -> Check {
    let socket = store.join("run/bolt.sock");
    let reply = || -> Result<String> {
        let mut stream = UnixStream::connect(&socket)?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        stream.write_all(b"GET /version HTTP/1.1\r\nHost: bolt\r\nConnection: close\r\n\r\n")?;
        let mut text = String::new();
        stream.take(16384).read_to_string(&mut text)?;
        let body = text.split_once("\r\n\r\n").context("no response")?.1;
        let body: serde_json::Value = serde_json::from_str(body.trim())?;
        Ok(body["Version"].as_str().context("no version")?.to_owned())
    };
    if !socket.exists() {
        return Check::ok("server", "the Docker API server is not running (optional)");
    }
    match reply() {
        Ok(version) if version == env!("CARGO_PKG_VERSION") => {
            Check::ok("server", "the Docker API server answers")
        }
        Ok(version) => Check::problem(
            "server",
            Status::Warn,
            format!("the Docker API server runs version {version}"),
            "Restart bolt serve to use this version",
        ),
        Err(e) => Check::problem(
            "server",
            Status::Warn,
            format!("the Docker API server does not answer: {e:#}"),
            "Stop bolt serve if it still runs, remove the old socket, then start it again",
        ),
    }
}

fn print(checks: &[Check]) {
    for check in checks {
        let mark = match check.status {
            Status::Ok => "ok",
            Status::Warn => "warn",
            Status::Fail => "FAIL",
        };
        println!("{mark:<5} {:<11} {}", check.id, check.detail);
        if let Some(fix) = &check.fix {
            println!("{:<17} -> {fix}", "");
        }
    }
    println!();
    if !healthy(checks) {
        println!("Bolt cannot run containers here yet.");
    } else if checks.iter().any(|check| check.status == Status::Warn) {
        println!("Bolt works here. The features marked warn need the steps shown.");
    } else {
        println!("Bolt works here.");
    }
}

pub fn execute(store: &Path, args: Vec<OsString>) -> Result<i32> {
    let json = match args.as_slice() {
        [] => false,
        [flag] if flag == "--json" => true,
        _ => bail!("usage: bolt doctor [--json]"),
    };
    let checks = checks(store);
    if json {
        println!("{}", summary(&checks));
    } else {
        print(&checks);
    }
    Ok(i32::from(!healthy(&checks)))
}

pub(crate) fn summary(checks: &[Check]) -> serde_json::Value {
    serde_json::json!({
        "ok": healthy(checks),
        "version": env!("CARGO_PKG_VERSION"),
        "checks": checks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_ignore_vendor_suffixes() {
        assert_eq!(version("6.8.0-155-generic"), Some((6, 8)));
        assert_eq!(version("5.15-custom"), Some((5, 15)));
        assert_eq!(version("custom"), None);
    }

    #[test]
    fn namespace_advice_names_the_policy_that_blocks() {
        let only = |name: &'static str, value| move |key: &str| (key == name).then_some(value);
        let advice = |name, value| namespace_fix(only(name, value));
        assert!(advice("kernel/apparmor_restrict_unprivileged_userns", 1).contains("AppArmor"));
        assert!(advice("kernel/unprivileged_userns_clone", 0).contains("userns_clone=1"));
        assert!(advice("user/max_user_namespaces", 0).contains("max_user_namespaces"));
        assert!(advice("user/max_user_namespaces", 9).contains("on the host"));
    }

    #[test]
    fn only_failures_make_the_host_unusable() {
        let warning = Check::problem("limits", Status::Warn, "none", "fix");
        assert!(healthy(&[Check::ok("kernel", "fine"), warning]));
        assert!(!healthy(&[Check::problem(
            "overlay",
            Status::Fail,
            "none",
            "fix"
        )]));
    }

    #[test]
    fn a_missing_store_is_checked_through_its_parent() {
        let dir = env::temp_dir();
        assert_eq!(existing(&dir.join("bolt-none/a/b")), Some(dir.as_path()));
        assert!(space(&dir).is_ok());
    }
}
