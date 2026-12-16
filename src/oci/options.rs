//! Mount options with the names of mount(8).
use anyhow::{bail, Result};

/// What the options of one mount ask for.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Options {
    pub bind: bool,
    pub recursive_bind: bool,
    /// Change the mount that is already at the destination.
    pub remount: bool,
    /// Attributes of this mount and of the whole tree below it, as the bits
    /// to set and to clear.
    pub single: (u64, u64),
    pub tree: (u64, u64),
    /// Propagation type, and true for a recursive change.
    pub propagation: Vec<(u64, bool)>,
    /// Flags of the filesystem instead of the mount.
    pub filesystem: libc::c_ulong,
    /// Options for the filesystem driver.
    pub data: Vec<String>,
}

const ATIME: u64 = libc::MOUNT_ATTR__ATIME;

/// Names, the bits to clear first and the bits to set.
const ATTRIBUTES: [(&str, u64, u64); 18] = [
    ("ro", 0, libc::MOUNT_ATTR_RDONLY),
    ("rw", libc::MOUNT_ATTR_RDONLY, 0),
    ("nosuid", 0, libc::MOUNT_ATTR_NOSUID),
    ("suid", libc::MOUNT_ATTR_NOSUID, 0),
    ("nodev", 0, libc::MOUNT_ATTR_NODEV),
    ("dev", libc::MOUNT_ATTR_NODEV, 0),
    ("noexec", 0, libc::MOUNT_ATTR_NOEXEC),
    ("exec", libc::MOUNT_ATTR_NOEXEC, 0),
    ("nodiratime", 0, libc::MOUNT_ATTR_NODIRATIME),
    ("diratime", libc::MOUNT_ATTR_NODIRATIME, 0),
    ("nosymfollow", 0, libc::MOUNT_ATTR_NOSYMFOLLOW),
    ("symfollow", libc::MOUNT_ATTR_NOSYMFOLLOW, 0),
    ("noatime", ATIME, libc::MOUNT_ATTR_NOATIME),
    ("strictatime", ATIME, libc::MOUNT_ATTR_STRICTATIME),
    ("relatime", ATIME, libc::MOUNT_ATTR_RELATIME),
    // These select the kernel's default again.
    ("atime", ATIME, libc::MOUNT_ATTR_RELATIME),
    ("norelatime", ATIME, libc::MOUNT_ATTR_RELATIME),
    ("nostrictatime", ATIME, libc::MOUNT_ATTR_RELATIME),
];

const PROPAGATION: [(&str, libc::c_ulong); 4] = [
    ("private", libc::MS_PRIVATE),
    ("shared", libc::MS_SHARED),
    ("slave", libc::MS_SLAVE),
    ("unbindable", libc::MS_UNBINDABLE),
];

/// Names, the flag and whether it is set.
const FILESYSTEM: [(&str, libc::c_ulong, bool); 11] = [
    ("sync", libc::MS_SYNCHRONOUS, true),
    ("async", libc::MS_SYNCHRONOUS, false),
    ("dirsync", libc::MS_DIRSYNC, true),
    ("mand", libc::MS_MANDLOCK, true),
    ("nomand", libc::MS_MANDLOCK, false),
    ("iversion", libc::MS_I_VERSION, true),
    ("noiversion", libc::MS_I_VERSION, false),
    ("silent", libc::MS_SILENT, true),
    ("loud", libc::MS_SILENT, false),
    ("lazytime", libc::MS_LAZYTIME, true),
    ("nolazytime", libc::MS_LAZYTIME, false),
];

fn attribute(name: &str) -> Option<(u64, u64)> {
    let found = ATTRIBUTES.iter().find(|(known, ..)| *known == name)?;
    Some((found.1, found.2))
}

/// A later option replaces an earlier one that contradicts it.
fn apply((set, clear): &mut (u64, u64), (remove, add): (u64, u64)) {
    *set = *set & !remove | add;
    *clear = *clear & !add | remove;
}

impl Options {
    pub fn parse(options: &[String]) -> Result<Self> {
        let mut parsed = Self::default();
        for option in options {
            parsed.add(option)?;
        }
        Ok(parsed)
    }

    fn add(&mut self, option: &str) -> Result<()> {
        let recursive = option.strip_prefix('r');
        let propagation = |name: &str| {
            let found = PROPAGATION.iter().find(|(known, _)| *known == name);
            found.map(|(_, kind)| *kind)
        };
        if let Some(change) = attribute(option) {
            apply(&mut self.single, change);
        } else if let Some(change) = recursive.and_then(attribute) {
            apply(&mut self.tree, change);
        } else if let Some(kind) = propagation(option) {
            self.propagation.push((kind, false));
        } else if let Some(kind) = recursive.and_then(propagation) {
            self.propagation.push((kind, true));
        } else if let Some((_, flag, set)) = FILESYSTEM.iter().find(|(name, ..)| *name == option) {
            if *set {
                self.filesystem |= flag;
            } else {
                self.filesystem &= !flag;
            }
        } else {
            match option {
                "bind" => self.bind = true,
                "rbind" => (self.bind, self.recursive_bind) = (true, true),
                "defaults" | "" => {}
                "remount" => self.remount = true,
                "idmap" | "ridmap" | "tmpcopyup" => {
                    bail!("the mount option {option:?} is not supported")
                }
                _ => self.data.push(option.into()),
            }
        }
        Ok(())
    }

    pub fn read_only(&self) -> bool {
        (self.single.0 | self.tree.0) & libc::MOUNT_ATTR_RDONLY != 0
    }

    /// Flags to mount a new filesystem, which has no mounts below it.
    pub fn flags(&self) -> libc::c_ulong {
        let set = self.single.0 | self.tree.0;
        let others = [
            (libc::MOUNT_ATTR_NODIRATIME, libc::MS_NODIRATIME),
            (libc::MOUNT_ATTR_NOSYMFOLLOW, libc::MS_NOSYMFOLLOW),
            (libc::MOUNT_ATTR_NOATIME, libc::MS_NOATIME),
            (libc::MOUNT_ATTR_STRICTATIME, libc::MS_STRICTATIME),
        ];
        let same = libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
        others
            .iter()
            .filter(|(attribute, _)| set & attribute != 0)
            .fold(set as libc::c_ulong & same, |flags, (_, flag)| flags | flag)
            | self.filesystem
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Options {
        let options: Vec<_> = text.split(',').map(String::from).collect();
        Options::parse(&options).unwrap()
    }

    #[test]
    fn options_follow_mount_and_the_last_one_wins() {
        let bind = parse("rbind,ro,nosuid,rprivate");
        assert!(bind.bind && bind.recursive_bind && bind.read_only());
        assert_eq!(
            bind.single.0,
            libc::MOUNT_ATTR_RDONLY | libc::MOUNT_ATTR_NOSUID
        );
        assert_eq!(bind.propagation, [(libc::MS_PRIVATE, true)]);
        assert!(!parse("ro,rw").read_only());
        assert!(parse("rw,ro").read_only());
        assert_eq!(parse("rro").tree, (libc::MOUNT_ATTR_RDONLY, 0));
        assert_eq!(parse("rrw").tree, (0, libc::MOUNT_ATTR_RDONLY));
        assert_eq!(
            parse("noatime,strictatime").single,
            (libc::MOUNT_ATTR_STRICTATIME, ATIME)
        );
        let data = parse("mode=755,size=64k,sync,defaults");
        assert_eq!(data.data, ["mode=755", "size=64k"]);
        assert_eq!(data.filesystem, libc::MS_SYNCHRONOUS);
        assert!(Options::parse(&["idmap".into()]).is_err());
        assert_eq!(
            parse("ro,nosuid,rnoexec,noatime,sync").flags(),
            libc::MS_RDONLY
                | libc::MS_NOSUID
                | libc::MS_NOEXEC
                | libc::MS_NOATIME
                | libc::MS_SYNCHRONOUS
        );
    }

    /// Every option that the specification requires.
    #[test]
    fn required_options_never_reach_the_filesystem() {
        let required = "async atime bind defaults dev diratime dirsync exec iversion lazytime \
            loud noatime nodev nodiratime noexec noiversion nolazytime norelatime nostrictatime \
            nosuid private rbind relatime ro rprivate rshared rslave runbindable rw shared \
            silent slave remount strictatime suid sync unbindable ratime rdev rdiratime rexec rnoatime \
            rnodiratime rnoexec rnorelatime rnostrictatime rnosuid rnosymfollow rrelatime rro \
            rrw rstrictatime rsuid rsymfollow nosymfollow symfollow";
        for option in required.split_ascii_whitespace() {
            assert!(parse(option).data.is_empty(), "{option}");
        }
    }
}
