//! A filesystem in memory that lives as long as the container's process. Its
//! pages count towards the container's memory limit.
use super::copy::check;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    ffi::CString,
    fmt::Write,
    fs::File,
    os::{fd::AsRawFd, unix::fs::MetadataExt},
};

const DEFAULTS: libc::c_ulong = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Tmpfs {
    flags: libc::c_ulong,
    mode: Option<u32>,
    size: Option<String>,
    inodes: Option<String>,
    uid: Option<u32>,
    gid: Option<u32>,
}

impl Default for Tmpfs {
    fn default() -> Self {
        Self {
            flags: DEFAULTS,
            mode: None,
            size: None,
            inodes: None,
            uid: None,
            gid: None,
        }
    }
}

impl Tmpfs {
    pub(crate) fn new(read_only: bool, size: Option<u64>, mode: Option<u32>) -> Result<Self> {
        ensure!(
            mode.is_none_or(|mode| mode <= 0o7777),
            "expected a tmpfs mode up to 7777"
        );
        Ok(Self {
            flags: DEFAULTS | if read_only { libc::MS_RDONLY } else { 0 },
            // Zero means the kernel's own limit, half of the memory.
            size: size.filter(|size| *size > 0).map(|size| size.to_string()),
            mode,
            ..Self::default()
        })
    }

    /// The options after `--tmpfs PATH:`. As in Docker, the last one wins.
    pub(crate) fn parse(options: &str) -> Result<Self> {
        let mut tmpfs = Self::default();
        for option in options.split(',').filter(|_| !options.is_empty()) {
            let (key, value) = option
                .split_once('=')
                .map_or((option, None), |(key, value)| (key, Some(value)));
            match value {
                None => tmpfs.flag(key)?,
                Some(value) => tmpfs
                    .value(key, value)
                    .with_context(|| format!("invalid tmpfs option {option:?}"))?,
            }
        }
        Ok(tmpfs)
    }

    fn flag(&mut self, name: &str) -> Result<()> {
        const ATIME: libc::c_ulong = libc::MS_NOATIME | libc::MS_RELATIME | libc::MS_STRICTATIME;
        let (clear, set) = match name {
            "defaults" => (0, 0),
            "ro" => (0, libc::MS_RDONLY),
            "rw" => (libc::MS_RDONLY, 0),
            "nosuid" => (0, libc::MS_NOSUID),
            "suid" => (libc::MS_NOSUID, 0),
            "noexec" => (0, libc::MS_NOEXEC),
            "exec" => (libc::MS_NOEXEC, 0),
            "nodev" => (0, libc::MS_NODEV),
            "dev" => {
                bail!("tmpfs option \"dev\" needs a host administrator, Bolt runs without one")
            }
            "noatime" => (ATIME, libc::MS_NOATIME),
            "relatime" | "atime" => (ATIME, libc::MS_RELATIME),
            "strictatime" => (ATIME, libc::MS_STRICTATIME),
            "nodiratime" => (0, libc::MS_NODIRATIME),
            "diratime" => (libc::MS_NODIRATIME, 0),
            _ => bail!("unsupported tmpfs option {name:?}"),
        };
        self.flags = self.flags & !clear | set;
        Ok(())
    }

    fn value(&mut self, key: &str, value: &str) -> Result<()> {
        match key {
            "size" => {
                if let Some(percent) = value.strip_suffix('%') {
                    let percent: u8 = percent.parse()?;
                    ensure!(percent <= 100, "expected at most 100%");
                    self.size = Some(format!("{percent}%"));
                } else {
                    // Here zero is the kernel's word for no limit, as in Docker.
                    self.size = Some(number(value)?.to_string());
                }
            }
            "nr_inodes" => self.inodes = Some(number(value)?.to_string()),
            "mode" => {
                let mode = u32::from_str_radix(value, 8)?;
                ensure!(mode <= 0o7777, "expected a mode up to 7777");
                self.mode = Some(mode);
            }
            "uid" => self.uid = Some(value.parse()?),
            "gid" => self.gid = Some(value.parse()?),
            _ => bail!("unsupported"),
        }
        Ok(())
    }

    pub(super) fn read_only(&self) -> bool {
        self.flags & libc::MS_RDONLY != 0
    }

    fn data(&self, mode: u32) -> String {
        let mut data = format!("mode={:o}", self.mode.unwrap_or(mode));
        for (key, value) in [("size", &self.size), ("nr_inodes", &self.inodes)] {
            if let Some(value) = value {
                write!(data, ",{key}={value}").expect("writing to a string");
            }
        }
        for (key, value) in [("uid", self.uid), ("gid", self.gid)] {
            if let Some(value) = value {
                write!(data, ",{key}={value}").expect("writing to a string");
            }
        }
        data
    }

    /// Mount on a pinned directory. One that was made for this mount is open
    /// to every user, another passes on its own mode.
    pub(super) fn mount(&self, target: &File, created: bool) -> Result<()> {
        let mode = if created {
            0o1777
        } else {
            target.metadata()?.mode() & 0o7777
        };
        let path = CString::new(format!("/proc/self/fd/{}", target.as_raw_fd()))?;
        let data = CString::new(self.data(mode))?;
        // SAFETY: terminated strings that live through the call. The path
        // names a descriptor of this process, not a location to look up.
        check(unsafe {
            libc::mount(
                c"tmpfs".as_ptr(),
                path.as_ptr(),
                c"tmpfs".as_ptr(),
                self.flags,
                data.as_ptr().cast(),
            )
        })
        .context(if self.uid.is_some() || self.gid.is_some() {
            "mounting tmpfs (its owner must be one of the store's mapped identities)"
        } else {
            "mounting tmpfs"
        })
    }
}

/// A count with one of the kernel's own suffixes.
fn number(text: &str) -> Result<u64> {
    let shift = match text.bytes().last() {
        Some(b'k' | b'K') => 10,
        Some(b'm' | b'M') => 20,
        Some(b'g' | b'G') => 30,
        _ => 0,
    };
    let digits = &text[..text.len() - usize::from(shift > 0)];
    ensure!(
        !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()),
        "expected a number with an optional k, m or g"
    );
    digits
        .parse::<u64>()?
        .checked_mul(1 << shift)
        .context("the number is too large")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_become_flags_and_kernel_data() -> Result<()> {
        let plain = Tmpfs::parse("")?;
        assert_eq!(plain, Tmpfs::default());
        assert_eq!(
            (plain.flags, plain.data(0o1777).as_str()),
            (DEFAULTS, "mode=1777")
        );
        let tmpfs = Tmpfs::parse("rw,exec,suid,noatime,size=1m,mode=700,uid=5,gid=7,nr_inodes=1k")?;
        assert_eq!(tmpfs.flags, libc::MS_NODEV | libc::MS_NOATIME);
        assert_eq!(
            tmpfs.data(0o755),
            "mode=700,size=1048576,nr_inodes=1024,uid=5,gid=7"
        );
        let last = Tmpfs::parse("rw,ro,size=1m,size=10%,exec,noexec")?;
        assert!(last.read_only() && last.flags & libc::MS_NOEXEC != 0);
        assert_eq!(last.size.as_deref(), Some("10%"));
        for invalid in [
            "foo",
            "dev",
            "bind",
            "shared",
            "size",
            "size=",
            "size=abc",
            "size=1t",
            "size=101%",
            "size=-1",
            "size=1m%",
            "mode=8",
            "mode=17777",
            "uid=-1",
            "uid=root",
            "mpol=default",
            "size=1,",
            "ro=1",
            "size=99999999999999999999",
            "size=1\0",
        ] {
            assert!(Tmpfs::parse(invalid).is_err(), "{invalid}");
        }
        Ok(())
    }
}
