//! Per-process limits, applied to a job and to every command run inside it.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::io;

#[allow(clippy::unnecessary_cast)] // The type differs between glibc and musl.
const NAMES: [(&str, u32); 15] = [
    ("core", libc::RLIMIT_CORE as u32),
    ("cpu", libc::RLIMIT_CPU as u32),
    ("data", libc::RLIMIT_DATA as u32),
    ("fsize", libc::RLIMIT_FSIZE as u32),
    ("locks", libc::RLIMIT_LOCKS as u32),
    ("memlock", libc::RLIMIT_MEMLOCK as u32),
    ("msgqueue", libc::RLIMIT_MSGQUEUE as u32),
    ("nice", libc::RLIMIT_NICE as u32),
    ("nofile", libc::RLIMIT_NOFILE as u32),
    ("nproc", libc::RLIMIT_NPROC as u32),
    ("rss", libc::RLIMIT_RSS as u32),
    ("rtprio", libc::RLIMIT_RTPRIO as u32),
    ("rttime", libc::RLIMIT_RTTIME as u32),
    ("sigpending", libc::RLIMIT_SIGPENDING as u32),
    ("stack", libc::RLIMIT_STACK as u32),
];

/// The field names match the Docker API. -1 means unlimited.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct Ulimit {
    pub name: String,
    pub hard: i64,
    pub soft: i64,
}

impl Ulimit {
    /// The command-line form NAME=SOFT[:HARD].
    pub(crate) fn parse(value: &str) -> Result<Self> {
        let (name, limits) = value
            .split_once('=')
            .context("expected --ulimit NAME=SOFT[:HARD]")?;
        let (soft, hard) = limits.split_once(':').unwrap_or((limits, limits));
        let number = |text: &str| {
            text.parse()
                .with_context(|| format!("invalid --ulimit value {text:?}"))
        };
        Ok(Self {
            name: name.to_owned(),
            soft: number(soft)?,
            hard: number(hard)?,
        })
    }

    fn resource(&self) -> Result<u32> {
        NAMES
            .iter()
            .find(|(name, _)| *name == self.name)
            .map(|(_, resource)| *resource)
            .with_context(|| format!("unknown ulimit {:?}", self.name))
    }

    fn values(&self) -> Result<libc::rlimit> {
        let value = |n: i64| match n {
            -1 => Some(libc::RLIM_INFINITY),
            n => libc::rlim_t::try_from(n).ok(),
        };
        let (soft, hard) = value(self.soft)
            .zip(value(self.hard))
            .with_context(|| format!("ulimit {} must be -1 or more", self.name))?;
        ensure!(
            soft <= hard,
            "ulimit {} has a soft limit above its hard limit",
            self.name
        );
        Ok(libc::rlimit {
            rlim_cur: soft,
            rlim_max: hard,
        })
    }

    pub(crate) fn apply(&self) -> Result<()> {
        let limit = self.values()?;
        // SAFETY: a known resource and an initialized limit.
        if unsafe { libc::setrlimit(self.resource()? as _, &limit) } != 0 {
            return Err(io::Error::last_os_error())
                .with_context(|| format!("setting ulimit {}", self.name));
        }
        Ok(())
    }
}

/// Only the host administrator can raise a hard limit, so compare with the
/// limits that this launcher, and therefore the job, inherits.
pub(super) fn validate(limits: &[Ulimit]) -> Result<()> {
    for (index, limit) in limits.iter().enumerate() {
        ensure!(
            limits[..index].iter().all(|other| other.name != limit.name),
            "duplicate ulimit {}",
            limit.name
        );
        let wanted = limit.values()?;
        let mut current = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: a known resource and a writable limit.
        if unsafe { libc::getrlimit(limit.resource()? as _, &mut current) } != 0 {
            return Err(io::Error::last_os_error()).context("reading ulimits");
        }
        ensure!(
            wanted.rlim_max <= current.rlim_max,
            "ulimit {}={} exceeds this account's hard limit of {}",
            limit.name,
            limit.hard,
            current.rlim_max
        );
    }
    Ok(())
}
