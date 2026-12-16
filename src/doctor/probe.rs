//! Try one kernel feature at a time in a child that exits right away, so a
//! failed container run can be traced to the part that is missing.
use anyhow::{bail, ensure, Context, Result};
use std::{
    env,
    ffi::CStr,
    fs::{self, DirBuilder},
    io::{self, Read, Write},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    ptr,
    time::{Duration, Instant},
};

fn check(code: libc::c_int) -> io::Result<()> {
    if code < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Run a probe in new user and mount namespaces. Nothing it mounts or
/// creates there outlives the child.
pub(super) fn isolated(probe: fn() -> Result<()>) -> Result<()> {
    let (mut reader, mut writer) = crate::exec::pipe()?;
    // SAFETY: the command line client is single threaded. The child reports
    // through its pipe and never returns through the caller's stack.
    let pid = unsafe { libc::fork() };
    check(pid)?;
    if pid == 0 {
        let result = enter().and_then(|()| probe());
        if let Err(e) = &result {
            let _ = write!(writer, "{e:#}");
        }
        unsafe { libc::_exit(i32::from(result.is_err())) }
    }
    drop(writer);
    let mut message = String::new();
    let read = reader.read_to_string(&mut message);
    let mut status = 0;
    // SAFETY: wait only for the child forked above.
    while unsafe { libc::waitpid(pid, &mut status, 0) } < 0 {
        let error = io::Error::last_os_error();
        ensure!(error.kind() == io::ErrorKind::Interrupted, error);
    }
    read?;
    ensure!(
        status == 0,
        "{}",
        if message.is_empty() {
            "the check stopped unexpectedly"
        } else {
            &message
        }
    );
    Ok(())
}

fn enter() -> Result<()> {
    // SAFETY: plain identity calls and one unshare in a private child.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    check(unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS) })
        .context("cannot create a user namespace")?;
    fs::write("/proc/self/setgroups", "deny")?;
    fs::write("/proc/self/uid_map", format!("0 {uid} 1"))?;
    fs::write("/proc/self/gid_map", format!("0 {gid} 1"))?;
    mount(c"none", c"/", c"", libc::MS_REC | libc::MS_PRIVATE, None)
}

fn mount(
    source: &CStr,
    target: &CStr,
    kind: &CStr,
    flags: libc::c_ulong,
    data: Option<&CStr>,
) -> Result<()> {
    // SAFETY: all strings remain live and NUL-terminated for mount(2).
    check(unsafe {
        libc::mount(
            source.as_ptr(),
            target.as_ptr(),
            kind.as_ptr(),
            flags,
            data.map_or(ptr::null(), |s| s.as_ptr().cast()),
        )
    })
    .with_context(|| format!("cannot mount {}", kind.to_string_lossy()))
}

pub(super) fn namespaces() -> Result<()> {
    let flags = libc::CLONE_NEWPID | libc::CLONE_NEWNET | libc::CLONE_NEWIPC | libc::CLONE_NEWUTS;
    // SAFETY: one integer argument in a private child.
    check(unsafe { libc::unshare(flags) }).context("cannot create container namespaces")
}

pub(super) fn overlay() -> Result<()> {
    // /tmp is only a mount point here. The host's own /tmp is not touched.
    mount(
        c"tmpfs",
        c"/tmp",
        c"tmpfs",
        libc::MS_NODEV | libc::MS_NOSUID,
        None,
    )?;
    env::set_current_dir("/tmp")?;
    for name in ["lower", "upper", "work", "root"] {
        fs::create_dir(name)?;
    }
    let options = c"lowerdir=lower,upperdir=upper,workdir=work,userxattr";
    mount(
        c"overlay",
        c"root",
        c"overlay",
        libc::MS_NODEV,
        Some(options),
    )
}

pub(super) fn bridge() -> Result<()> {
    namespaces()?;
    let out = Command::new("ip")
        .args(["-batch", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            let commands = "link add br0 type bridge\nlink add a0 type veth peer name b0\n";
            let mut stdin = child.stdin.take().expect("piped input");
            stdin.write_all(commands.as_bytes())?;
            drop(stdin);
            child.wait_with_output()
        })
        .context("starting ip")?;
    ensure!(
        out.status.success(),
        "cannot create a bridge: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(())
}

/// A private temporary directory, removed when dropped.
pub(crate) struct Scratch(pub(crate) PathBuf);

impl Scratch {
    pub(crate) fn new(purpose: &str) -> Result<Self> {
        Self::within(&env::temp_dir(), &format!("bolt-{purpose}"))
    }

    pub(crate) fn within(parent: &Path, prefix: &str) -> Result<Self> {
        for n in 0..128 {
            let path = parent.join(format!("{prefix}-{}-{n}", std::process::id()));
            match DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e).context("creating a temporary directory"),
            }
        }
        bail!("cannot allocate a temporary directory")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Run a real container from a temporary store with this same program, and
/// time the second run. The first one also prepares the new image.
pub(super) fn container() -> Result<Duration> {
    let scratch = Scratch::new("doctor")?;
    let archive = scratch.0.join("image.tar");
    fs::write(&archive, image()?)?;
    let program = env::current_exe()?;
    let bolt = || {
        let mut command = Command::new(&program);
        command.env("BOLT_HOME", &scratch.0).stdin(Stdio::null());
        command
    };
    let run = |command: &mut Command, step: &str| -> Result<Duration> {
        let start = Instant::now();
        let out = command.output()?;
        let took = start.elapsed();
        ensure!(
            out.status.success(),
            "cannot {step} a test container ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
        Ok(took)
    };
    run(bolt().args(["import", "doctor"]).arg(&archive), "prepare")?;
    run(bolt().args(["run", "doctor", "/bin/true"]), "run")?;
    run(bolt().args(["run", "doctor", "/bin/true"]), "run")
}

/// The smallest image that can run: one static program that exits with 0.
/// It needs no download and no file from the host.
pub(crate) fn image() -> Result<Vec<u8>> {
    let mut tar = tar::Builder::new(Vec::new());
    for name in ["bin/", "dev/", "proc/", "tmp/"] {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Directory);
        header.set_mode(0o755);
        header.set_size(0);
        tar.append_data(&mut header, name, io::empty())?;
    }
    let program = exit_program()?;
    let mut header = tar::Header::new_gnu();
    header.set_mode(0o755);
    header.set_size(program.len() as u64);
    tar.append_data(&mut header, "bin/true", program.as_slice())?;
    Ok(tar.into_inner()?)
}

fn exit_program() -> Result<Vec<u8>> {
    const BASE: u64 = 0x40_0000;
    const HEADERS: u64 = 64 + 56;
    let (machine, code): (u16, &[u8]) = match env::consts::ARCH {
        // xor edi, edi; mov eax, 60; syscall
        "x86_64" => (62, &[0x31, 0xff, 0xb8, 60, 0, 0, 0, 0x0f, 0x05]),
        // mov x0, 0; mov x8, 93; svc 0
        "aarch64" => (
            183,
            &[
                0x00, 0x00, 0x80, 0xd2, 0xa8, 0x0b, 0x80, 0xd2, 0x01, 0x00, 0x00, 0xd4,
            ],
        ),
        other => bail!("no test program for {other}"),
    };
    let size = HEADERS + code.len() as u64;
    let mut elf = b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0".to_vec();
    // ELF header: executable, machine, version, entry, program headers at 64.
    elf.extend(2u16.to_le_bytes());
    elf.extend(machine.to_le_bytes());
    elf.extend(1u32.to_le_bytes());
    for value in [BASE + HEADERS, 64, 0] {
        elf.extend(value.to_le_bytes());
    }
    elf.extend(0u32.to_le_bytes());
    for value in [64u16, 56, 1, 64, 0, 0] {
        elf.extend(value.to_le_bytes());
    }
    // One loadable, readable and executable segment holds the whole file.
    elf.extend(1u32.to_le_bytes());
    elf.extend(5u32.to_le_bytes());
    for value in [0, BASE, BASE, size, size, 0x1_0000] {
        elf.extend(value.to_le_bytes());
    }
    elf.extend(code);
    Ok(elf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write, os::unix::fs::OpenOptionsExt};

    #[test]
    fn the_test_program_runs_and_exits_cleanly() -> Result<()> {
        let scratch = Scratch::new("doctor")?;
        let path = scratch.0.join("true");
        let mut file = fs::File::options()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(&path)?;
        file.write_all(&exit_program()?)?;
        drop(file);
        // A parallel test can fork while the file is still open for writing.
        for _ in 0..50 {
            match Command::new(&path).status() {
                Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                status => {
                    ensure!(status?.success(), "unexpected exit status");
                    return Ok(());
                }
            }
        }
        bail!("the program stayed busy")
    }

    #[test]
    fn a_temporary_store_is_private_and_removed() -> Result<()> {
        use std::os::unix::fs::MetadataExt;
        let scratch = Scratch::new("doctor")?;
        let path = scratch.0.clone();
        assert_eq!(path.metadata()?.mode() & 0o777, 0o700);
        drop(scratch);
        assert!(!path.exists());
        Ok(())
    }
}
