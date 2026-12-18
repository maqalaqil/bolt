//! `newuidmap` and `newgidmap` for the single engine account of this VM.
//!
//! The engine asks for its container ID mapping through these setuid programs
//! on every Linux host. The rules match the distribution tools: the target
//! process must belong to the caller, and every host ID must be either the
//! caller's own or inside its delegated range.
use std::{
    fs, io,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

#[derive(Debug, PartialEq)]
struct Range {
    inside: u32,
    outside: u32,
    count: u32,
}

fn denied(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message.to_owned())
}

fn ranges(values: &[String]) -> Option<Vec<Range>> {
    if values.is_empty() || values.len() % 3 != 0 || values.len() > 3 * 8 {
        return None;
    }
    let parse = |text: &String| -> Option<u32> {
        text.bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| text.parse().ok())?
    };
    values
        .chunks_exact(3)
        .map(|item| {
            let range = Range {
                inside: parse(&item[0])?,
                outside: parse(&item[1])?,
                count: parse(&item[2])?,
            };
            (range.count > 0
                && range.inside.checked_add(range.count).is_some()
                && range.outside.checked_add(range.count).is_some())
            .then_some(range)
        })
        .collect()
}

/// `delegations` has the format of /etc/subuid.
fn allowed(range: &Range, own: u32, names: [&str; 2], delegations: &str) -> bool {
    (range.outside == own && range.count == 1) || delegated(range, names, delegations)
}

fn delegated(range: &Range, names: [&str; 2], delegations: &str) -> bool {
    delegations.lines().any(|line| {
        let fields = line.split(':').collect::<Vec<_>>();
        let [name, start, count] = fields[..] else {
            return false;
        };
        let (Ok(start), Ok(count)) = (start.parse::<u32>(), count.parse::<u32>()) else {
            return false;
        };
        names.contains(&name)
            && range.outside >= start
            && start
                .checked_add(count)
                .is_some_and(|end| range.outside + range.count <= end)
    })
}

pub fn run(program: &str, arguments: &[String]) -> io::Result<()> {
    // SAFETY: plain credential queries.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    let (kind, own) = match program {
        "newuidmap" => ("uid", uid),
        _ => ("gid", gid),
    };
    let usage = || denied("expected a process ID and ID ranges");
    let (pid, values) = arguments.split_first().ok_or_else(usage)?;
    if pid.is_empty() || !pid.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(usage());
    }
    let ranges = ranges(values).ok_or_else(usage)?;
    let users = fs::read_to_string("/etc/passwd")?;
    let name = users
        .lines()
        .find_map(|line| {
            let mut fields = line.split(':');
            let name = fields.next()?;
            (fields.nth(1)?.parse::<u32>().ok()? == uid).then_some(name)
        })
        .ok_or_else(|| denied("the caller has no account"))?;
    let delegations = fs::read_to_string(format!("/etc/sub{kind}"))?;
    let numeric = uid.to_string();
    if !ranges
        .iter()
        .all(|range| allowed(range, own, [name, &numeric], &delegations))
    {
        return Err(denied("the range is not delegated to the caller"));
    }
    // Hold the directory, so a reused process ID cannot replace the target
    // between the ownership check and the write.
    let directory = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(Path::new("/proc").join(pid))?;
    let owner = directory.metadata()?;
    if owner.uid() != uid || owner.gid() != gid {
        return Err(denied("the process belongs to another account"));
    }
    let map = ranges
        .iter()
        .map(|range| format!("{} {} {}\n", range.inside, range.outside, range.count))
        .collect::<String>();
    use std::os::fd::AsRawFd;
    let target = |file: &str| format!("/proc/self/fd/{}/{file}", directory.as_raw_fd());
    // Like newgidmap: a mapping of nothing but the caller's own group must not
    // let the process drop its other groups, which may deny it access.
    if kind == "gid"
        && !ranges
            .iter()
            .any(|range| delegated(range, [name, &numeric], &delegations))
    {
        fs::write(target("setgroups"), "deny")?;
    }
    let target = target(&format!("{kind}_map"));
    fs::write(target, map)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Option<Vec<Range>> {
        ranges(&text.split(' ').map(str::to_owned).collect::<Vec<_>>())
    }

    #[test]
    fn accepts_only_complete_numeric_ranges() {
        assert_eq!(parse("0 501 1 1 100000 65536").unwrap().len(), 2);
        for bad in [
            "",
            "0 1",
            "0 1 0",
            "-1 1 1",
            "0 x 1",
            "0 4294967295 2",
            "+0 1 1",
        ] {
            assert!(parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn only_own_and_delegated_ids_can_be_mapped() {
        let delegated = "other:200000:65536\nbolt:100000:65536\nbroken:1\n";
        let ok = |inside, outside, count| {
            let range = Range {
                inside,
                outside,
                count,
            };
            allowed(&range, 501, ["bolt", "501"], delegated)
        };
        assert!(ok(0, 501, 1));
        assert!(ok(1, 100000, 65536));
        assert!(ok(1, 165535, 1));
        assert!(!ok(0, 0, 1));
        assert!(!ok(0, 501, 2));
        assert!(!ok(1, 99999, 2));
        assert!(!ok(1, 165535, 2));
        assert!(!ok(1, 200000, 1));
    }

    #[test]
    fn only_delegated_ranges_keep_supplementary_groups() {
        let delegations = "bolt:100000:65536\n";
        let range = |outside, count| Range {
            inside: 0,
            outside,
            count,
        };
        // The caller's own group alone gets setgroups denied, as newgidmap does.
        assert!(!delegated(&range(501, 1), ["bolt", "501"], delegations));
        assert!(delegated(
            &range(100000, 65536),
            ["bolt", "501"],
            delegations
        ));
        assert!(!delegated(
            &range(100000, 65536),
            ["other", "502"],
            delegations
        ));
    }
}
