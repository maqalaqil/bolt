//! Resolve a container user against the account files inside its own root.
//! The lookup follows Docker: numeric IDs need no account, and an explicit
//! group replaces the supplementary groups listed for the user.
use super::identity::IDS;
use crate::config::User;
use anyhow::{ensure, Context, Result};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::Read,
    os::unix::ffi::{OsStrExt, OsStringExt},
};

// Account files are image content. Bound what a launch is willing to read.
const MAX_FILE: u64 = 4 << 20;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Account {
    pub uid: u32,
    pub gid: u32,
    /// Supplementary groups, starting with the primary group.
    pub groups: Vec<u32>,
    pub home: OsString,
}

impl Account {
    /// A compact record for the image store. A value that does not survive
    /// the round trip is simply read from the container again.
    pub(crate) fn to_text(&self) -> OsString {
        let groups: Vec<_> = self.groups.iter().map(u32::to_string).collect();
        let mut text = OsString::from(format!(
            "account:{}:{}:{}:",
            self.uid,
            self.gid,
            groups.join(",")
        ));
        text.push(&self.home);
        text
    }

    pub(crate) fn from_text(text: &OsStr) -> Option<Self> {
        let [kind, uid, gid, groups, home] = fields(text.as_bytes())?;
        if kind != b"account" {
            return None;
        }
        Some(Self {
            uid: number(uid)?,
            gid: number(gid)?,
            groups: groups
                .split(|b| *b == b',')
                .map(number)
                .collect::<Option<_>>()?,
            home: OsString::from_vec(home.to_vec()),
        })
    }
}

fn number(text: &[u8]) -> Option<u32> {
    let text = std::str::from_utf8(text).ok()?;
    (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

fn fields<const N: usize>(line: &[u8]) -> Option<[&[u8]; N]> {
    let mut parts = line.split(|b| *b == b':');
    let mut fields = [&[][..]; N];
    for field in &mut fields {
        *field = parts.next()?;
    }
    Some(fields)
}

fn lines(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    data.split(|b| *b == b'\n')
}

pub(crate) fn resolve(
    user: &User,
    extra: &[String],
    passwd: &[u8],
    group: &[u8],
) -> Result<Account> {
    let (name, wanted) = user.parts();
    // An omitted user is root, with root's configured groups and home.
    let key = if name.is_empty() { "0" } else { name };
    // Root exists in every container, even one without account files.
    let id = number(key.as_bytes()).or((key == "root").then_some(0));
    let record = lines(passwd).find_map(|line| {
        let [login, _, uid, gid, _, home] = fields(line)?;
        let uid = number(uid)?;
        (login == key.as_bytes() || Some(uid) == id).then_some((login, uid, number(gid)?, home))
    });
    let (login, uid, mut gid, home) = match (record, id) {
        (Some(record), _) => record,
        (None, Some(uid)) => (&[][..], uid, 0, &b"/"[..]),
        (None, None) => {
            anyhow::bail!("unable to find user {name}: no matching entries in passwd file")
        }
    };
    let find = |key: &str| -> Result<u32> {
        let id = number(key.as_bytes()).or((key == "root").then_some(0));
        lines(group)
            .find_map(|line| {
                let [name, _, gid] = fields(line)?;
                let gid = number(gid)?;
                (name == key.as_bytes() || Some(gid) == id).then_some(gid)
            })
            .or(id)
            .with_context(|| {
                format!("unable to find group {key}: no matching entries in group file")
            })
    };
    let mut groups = Vec::new();
    if let Some(wanted) = wanted {
        gid = find(wanted)?;
        groups.push(gid);
    } else {
        groups.push(gid);
        if !login.is_empty() {
            groups.extend(lines(group).filter_map(|line| {
                let [_, _, gid, members] = fields(line)?;
                members
                    .split(|b| *b == b',')
                    .any(|member| member == login)
                    .then(|| number(gid))
                    .flatten()
            }));
        }
    }
    for name in extra {
        groups.push(find(name)?);
    }
    let mut unique = Vec::with_capacity(groups.len());
    for id in groups {
        if !unique.contains(&id) {
            unique.push(id);
        }
    }
    ensure!(
        uid <= IDS && unique.iter().all(|id| *id <= IDS),
        "container user and group IDs must be at most {IDS}"
    );
    Ok(Account {
        uid,
        gid,
        groups: unique,
        home: OsString::from_vec(if home.is_empty() { b"/" } else { home }.to_vec()),
    })
}

fn read(path: &str) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    match File::open(path) {
        Ok(mut file) => {
            let info = file.metadata()?;
            ensure!(info.is_file(), "{path} is not a regular file");
            ensure!(info.len() <= MAX_FILE, "{path} is too large");
            // Every launch reads these small files. Use one sized read.
            data.resize(info.len() as usize, 0);
            let mut filled = 0;
            while filled < data.len() {
                match file.read(&mut data[filled..])? {
                    0 => break,
                    n => filled += n,
                }
            }
            data.truncate(filled);
        }
        // Minimal images have no account files. Numeric users still work.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("reading {path}")),
    }
    Ok(data)
}

/// Called after the container root is in place, so mounted account files and
/// changes made by an earlier run of the same container are honoured.
pub(super) fn lookup(user: &User, extra: &[String]) -> Result<Account> {
    resolve(user, extra, &read("/etc/passwd")?, &read("/etc/group")?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSWD: &[u8] = b"root:x:0:0:root:/root:/bin/sh\nbad line\npostgres:x:70:70::/var/lib/postgresql:/bin/sh\nweb:x:1001:33::/srv:/bin/false\nhuge:x:70000:1::/:/bin/sh\n";
    const GROUP: &[u8] =
        b"root:x:0:root\nbin:x:1:root,daemon\npostgres:x:70:\nwww:x:33:\nmedia:x:44:web,other\n";

    fn find(user: &str, extra: &[&str]) -> Result<Account> {
        let extra: Vec<_> = extra.iter().map(|s| s.to_string()).collect();
        resolve(&User::parse(user)?, &extra, PASSWD, GROUP)
    }

    #[test]
    fn names_and_numbers_select_the_same_account() {
        for user in ["web", "1001"] {
            let account = find(user, &[]).unwrap();
            assert_eq!((account.uid, account.gid), (1001, 33));
            assert_eq!(account.groups, [33, 44]);
            assert_eq!(account.home, "/srv");
        }
        for user in ["", "0", "root"] {
            let account = find(user, &[]).unwrap();
            assert_eq!((account.uid, account.gid), (0, 0));
            assert_eq!(account.groups, [0, 1]);
            assert_eq!(account.home, "/root");
        }
    }

    #[test]
    fn images_without_account_files_still_have_root_and_numbers() {
        for (user, ids) in [("", (0, 0)), ("root:root", (0, 0)), ("7:8", (7, 8))] {
            let account = resolve(&User::parse(user).unwrap(), &[], b"", b"").unwrap();
            assert_eq!((account.uid, account.gid), ids, "{user}");
            assert_eq!(account.groups, [ids.1]);
            assert_eq!(account.home, "/");
        }
        assert!(resolve(&User::parse("web").unwrap(), &[], b"", b"").is_err());
    }

    #[test]
    fn stored_accounts_round_trip_or_are_ignored() {
        let account = find("web", &[]).unwrap();
        assert_eq!(Account::from_text(&account.to_text()), Some(account));
        for text in ["", "account:0:0", "other:0:0:0:/", "account:x:0:0:/"] {
            assert_eq!(Account::from_text(text.as_ref()), None, "{text}");
        }
    }

    #[test]
    fn explicit_and_added_groups() {
        assert_eq!(find("web:postgres", &[]).unwrap().groups, [70]);
        assert_eq!(find("web:5", &[]).unwrap().gid, 5);
        assert_eq!(
            find("web", &["postgres", "999", "media"]).unwrap().groups,
            [33, 44, 70, 999]
        );
        let unknown = find("4000", &[]).unwrap();
        assert_eq!((unknown.uid, unknown.gid), (4000, 0));
        assert_eq!(unknown.groups, [0]);
        assert_eq!(unknown.home, "/");
    }

    #[test]
    fn missing_or_unmapped_accounts_fail() {
        for (user, group) in [
            ("nobody", None),
            ("web:missing", None),
            ("web", Some("missing")),
            ("huge", None),
            ("65537", None),
            ("1:65537", None),
        ] {
            let extra: Vec<&str> = group.into_iter().collect();
            assert!(find(user, &extra).is_err(), "{user} {group:?}");
        }
        assert!(resolve(&User::parse("web").unwrap(), &[], b"", b"").is_err());
        assert_eq!(
            resolve(&User::default(), &[], b"", b"").unwrap().groups,
            [0]
        );
    }
}
