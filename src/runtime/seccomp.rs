//! System call filters. The default equals Docker's default profile. Programs
//! for the usual options are compiled ahead of time, see `builtin`.
//!
//! Bolt adds a few rules that no profile can remove. See `permanent`.
mod bpf;
mod builtin;
mod defaults;
mod profile;
mod table;

use super::{capabilities::Privileges, check};
use anyhow::{ensure, Context, Result};
use std::{borrow::Cow, ffi::OsString, fs, io::Read, path::Path};

// Return values of a filter, from linux/seccomp.h.
const KILL_PROCESS: u32 = 0x8000_0000;
const KILL_THREAD: u32 = 0;
const TRAP: u32 = 0x0003_0000;
const ERRNO: u32 = 0x0005_0000;
const TRACE: u32 = 0x7ff0_0000;
const LOG: u32 = 0x7ffc_0000;
const ALLOW: u32 = 0x7fff_0000;
const DENY: u32 = ERRNO | libc::EPERM as u32;
const MISSING: u32 = ERRNO | libc::ENOSYS as u32;

const MAX_PROFILE: u64 = 1 << 20;

/// The filter a container asks for with `--security-opt seccomp=...`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Choice {
    #[default]
    Default,
    Unconfined,
    /// A profile in Docker's JSON format, already validated.
    Custom(String),
}

impl Choice {
    /// Docker sends the contents of a profile, never a path on the client.
    pub(super) fn parse(value: &str) -> Result<Self> {
        Ok(match value {
            "builtin" => Self::Default,
            "unconfined" => Self::Unconfined,
            json if json.trim_start().starts_with('{') => {
                ensure!(
                    json.len() as u64 <= MAX_PROFILE,
                    "the seccomp profile exceeds 1 MiB"
                );
                // Conditions can depend on the presence or absence of one.
                for caps in [0, super::capabilities::ALL] {
                    profile::compile(json, caps, &[]).context("invalid seccomp profile")?;
                }
                Self::Custom(json.into())
            }
            _ => anyhow::bail!("expected seccomp=builtin, seccomp=unconfined or a JSON profile"),
        })
    }

    /// The option as Docker reports it, unless it is the default.
    fn option(&self) -> Option<String> {
        match self {
            Self::Default => None,
            Self::Unconfined => Some("seccomp=unconfined".into()),
            Self::Custom(json) => Some(format!("seccomp={json}")),
        }
    }
}

/// Replace `seccomp=FILE` by the contents of the file, like the Docker CLI.
fn load(option: &str) -> Result<String> {
    let path = match option.split_once(['=', ':']) {
        Some(("seccomp", path)) if !["builtin", "unconfined"].contains(&path) => path,
        _ => return Ok(option.into()),
    };
    if path.trim_start().starts_with('{') {
        return Ok(option.into());
    }
    let mut json = String::new();
    let file = fs::File::open(path).with_context(|| format!("opening seccomp profile {path:?}"))?;
    ensure!(
        file.metadata()?.is_file(),
        "the seccomp profile {path:?} is not a regular file"
    );
    file.take(MAX_PROFILE + 1)
        .read_to_string(&mut json)
        .with_context(|| format!("reading seccomp profile {path:?}"))?;
    Ok(format!("seccomp={json}"))
}

/// Resolve the path in `seccomp=FILE` against a Compose project.
pub(crate) fn relative_to(directory: &Path, option: &str) -> OsString {
    match option.split_once(['=', ':']) {
        Some(("seccomp", path))
            if !["builtin", "unconfined"].contains(&path)
                && !path.trim_start().starts_with('{') =>
        {
            let mut option = OsString::from("seccomp=");
            option.push(directory.join(path));
            option
        }
        _ => option.into(),
    }
}

fn capabilities_of(name: &str) -> Result<u64> {
    super::capabilities::bit(name).with_context(|| format!("unknown capability {name:?}"))
}

impl Privileges {
    /// Parse one `--security-opt` value that can name a local file. The API
    /// never opens paths for its clients.
    pub(crate) fn security_file(&mut self, option: &str) -> Result<()> {
        self.security(&load(option)?)
    }

    /// Options for `docker inspect`.
    pub(crate) fn security_options(&self) -> Option<Vec<String>> {
        let privileges = self.no_new_privileges.then(|| "no-new-privileges".into());
        let options: Vec<_> = privileges
            .into_iter()
            .chain(self.seccomp.option())
            .chain(
                self.apparmor
                    .as_ref()
                    .map(|name| format!("apparmor={name}")),
            )
            .chain(self.label_disabled.then(|| "label=disable".into()))
            .collect();
        (!options.is_empty()).then_some(options)
    }
}

/// A condition on one system call argument: (argument & mask) OP value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Test {
    argument: u8,
    compare: Compare,
    value: u64,
    mask: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Compare {
    Equal,
    NotEqual,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
}

/// The action for some system calls if all conditions hold. When several
/// rules match one call, the strictest action applies, as in the kernel.
#[derive(Clone, Debug)]
struct Rule<'a> {
    names: Vec<&'a str>,
    action: u32,
    tests: Vec<Test>,
}

impl<'a> Rule<'a> {
    fn new(names: &'a str, action: u32) -> Self {
        Self {
            names: names.split_ascii_whitespace().collect(),
            action,
            tests: Vec::new(),
        }
    }

    /// The kernel reads this argument as a 32-bit integer and ignores the
    /// rest, so a rule that denies a value must ignore the rest as well.
    fn when(mut self, argument: u8, value: u32) -> Self {
        self.tests.push(Test {
            argument,
            compare: Compare::Equal,
            value: value.into(),
            mask: u32::MAX.into(),
        });
        self
    }
}

/// Rules that stay active with every profile, with `seccomp=unconfined` and
/// with `--privileged`. None of them affects a namespaced resource.
fn permanent(terminal: bool) -> Vec<Rule<'static>> {
    // The i386 form of socket whose arguments a filter cannot read. C
    // libraries use the direct call since Linux 4.3.
    const SOCKET: u32 = 1;
    let mut rules = vec![
        // Programs treat this like a kernel without key management.
        Rule::new("keyctl add_key request_key", MISSING),
        Rule::new("socket", DENY).when(0, libc::AF_VSOCK as u32),
        Rule::new("socketcall", DENY).when(0, SOCKET),
    ];
    if terminal {
        const TIOCLINUX: u32 = 0x541c;
        const TIOCSTI: u32 = 0x5412;
        rules.push(Rule::new("ioctl", DENY).when(1, TIOCSTI));
        rules.push(Rule::new("ioctl", DENY).when(1, TIOCLINUX));
    }
    rules
}

/// A program ready for the kernel, one instruction in each element.
pub(crate) struct Filter {
    program: Cow<'static, [u64]>,
    flags: u32,
    /// The containers with the default program can share one empty keyring.
    default: bool,
}

impl Filter {
    /// `terminal` is set for a container that shares its caller's terminal.
    pub(super) fn new(privileges: &Privileges, terminal: bool) -> Result<Self> {
        let caps = privileges.set();
        let mut rules = permanent(terminal);
        let (program, flags) = match &privileges.seccomp {
            Choice::Custom(json) => profile::compile(json, caps, &rules)?,
            Choice::Default if !privileges.privileged => {
                let prepared = builtin::program(caps).filter(|_| !terminal);
                if let Some(program) = prepared {
                    return Ok(Self {
                        program: Cow::Borrowed(program),
                        flags: 0,
                        default: true,
                    });
                }
                rules.extend(defaults::rules(caps, bpf::HOST[0]));
                (bpf::compile(&rules, DENY, &bpf::HOST)?, 0)
            }
            Choice::Default | Choice::Unconfined => {
                rules.push(Rule::new(IO_URING, DENY));
                (bpf::compile(&rules, ALLOW, &bpf::HOST)?, 0)
            }
        };
        Ok(Self {
            program: program.into(),
            flags,
            default: !privileges.privileged && privileges.seccomp == Choice::Default,
        })
    }

    /// Exactly the rules of a profile in the format of an OCI configuration.
    pub(crate) fn from_profile(json: &str) -> Result<Self> {
        let (program, flags) = profile::compile(json, 0, &[])?;
        Ok(Self {
            program: program.into(),
            flags,
            default: false,
        })
    }

    /// Confine the calling thread and everything it starts. This needs either
    /// no_new_privs or CAP_SYS_ADMIN in the caller's user namespace.
    pub(super) fn install(&self) -> Result<()> {
        new_keyring(self.default)?;
        self.load()
    }

    /// Install only the filter and keep the keyring.
    pub(crate) fn load(&self) -> Result<()> {
        const SET_MODE_FILTER: u32 = 1;
        let program = libc::sock_fprog {
            len: self.program.len() as u16,
            filter: self.program.as_ptr().cast_mut().cast(),
        };
        // SAFETY: on a little-endian host each u64 has the layout of one
        // sock_filter. The kernel copies the program and never writes to it.
        check(unsafe {
            libc::syscall(
                libc::SYS_seccomp,
                SET_MODE_FILTER,
                self.flags,
                std::ptr::from_ref(&program),
            )
        } as i32)
        .context("installing the system call filter (requires CONFIG_SECCOMP_FILTER)")
    }
}

/// Start with an empty session keyring, as Docker does. An account can own
/// only a few hundred keys, so ordinary containers share one by name. Others
/// get a keyring each.
pub(crate) fn new_keyring(share: bool) -> Result<()> {
    const JOIN_SESSION_KEYRING: libc::c_int = 1;
    const SETPERM: libc::c_int = 5;
    // Everything for its holder. Others of this account may find it by name.
    const FINDABLE: libc::c_uint = 0x3f09_0000;
    let name = if share {
        c"bolt-containers".as_ptr()
    } else {
        std::ptr::null()
    };
    // SAFETY: the kernel copies the name. Null creates an anonymous keyring.
    let keyring = unsafe { libc::syscall(libc::SYS_keyctl, JOIN_SESSION_KEYRING, name) };
    if keyring < 0 {
        let error = std::io::Error::last_os_error();
        // This kernel has no key management at all.
        if error.raw_os_error() == Some(libc::ENOSYS) {
            return Ok(());
        }
        return Err(error).context("creating the container's session keyring");
    }
    if share {
        // SAFETY: integer arguments. Failure only means one more keyring.
        unsafe { libc::syscall(libc::SYS_keyctl, SETPERM, keyring, FINDABLE) };
    }
    Ok(())
}

// A large kernel interface whose requests bypass system call filters. A
// custom profile can allow it by name.
const IO_URING: &str = "io_uring_setup io_uring_enter io_uring_register";

/// True if a standard stream is a terminal that Bolt did not create.
pub(super) fn shares_terminal() -> bool {
    // SAFETY: isatty only inspects a descriptor.
    (0..=2).any(|fd| unsafe { libc::isatty(fd) } == 1)
}

#[cfg(test)]
mod tests;
