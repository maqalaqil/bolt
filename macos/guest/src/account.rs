//! The account of the engine: the numeric IDs of the Mac user, so that files in
//! shared folders have the same owner on both sides.
use crate::sys;
use std::{
    fs, io,
    os::unix::fs::{chown, lchown, MetadataExt},
    path::Path,
    sync::OnceLock,
};

const NOBODY: u32 = 65534;
static IDS: OnceLock<(u32, u32)> = OnceLock::new();

/// IDs that Linux or the container range uses itself are refused.
fn parse(arguments: &str) -> Option<(u32, u32)> {
    let value = arguments
        .split_ascii_whitespace()
        .find_map(|word| word.strip_prefix("bolt.user="))?;
    let (user, group) = value.split_once(':')?;
    let (user, group) = (user.parse().ok()?, group.parse().ok()?);
    let free = |id: u32| (1..100_000).contains(&id) || (165_536..1 << 31).contains(&id);
    (user >= 500 && free(user) && free(group)).then_some((user, group))
}

pub fn set(arguments: &str) {
    let _ = IDS.set(parse(arguments).unwrap_or((NOBODY, NOBODY)));
}

pub fn user() -> u32 {
    IDS.get().map_or(NOBODY, |ids| ids.0)
}

pub fn group() -> u32 {
    IDS.get().map_or(NOBODY, |ids| ids.1)
}

pub fn own(path: impl AsRef<Path>) -> io::Result<()> {
    chown(path, Some(user()), Some(group()))
}

/// The system image is read-only, so a generated account list covers its own.
pub fn register() -> io::Result<()> {
    const LIST: &str = "/run/passwd";
    let others = fs::read_to_string("/etc/passwd")?;
    let entry = format!(
        "bolt:x:{}:{}:Bolt engine:/run/tmp:/sbin/nologin\n",
        user(),
        group()
    );
    fs::write(LIST, entry + &others)?;
    sys::mount(LIST, "/etc/passwd", "", libc::MS_BIND, "")
}

/// Take over a store once from the account that earlier versions used. Files of
/// other container users keep their IDs. The top folder changes last, so an
/// interrupted run starts again.
pub fn adopt(store: &str, former: u32) -> io::Result<()> {
    let owner = fs::symlink_metadata(store)?.uid();
    if owner == user() {
        return Ok(());
    }
    if owner == former && fs::symlink_metadata(format!("{store}/tags")).is_ok() {
        adopt_below(Path::new(store), former)?;
    }
    own(store)
}

fn adopt_below(directory: &Path, former: u32) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let status = entry.metadata()?;
        let id = |current: u32, new: u32| (current == former).then_some(new);
        let (uid, gid) = (id(status.uid(), user()), id(status.gid(), group()));
        if uid.is_some() || gid.is_some() {
            let special = status.mode() & 0o7000;
            lchown(entry.path(), uid, gid)?;
            if special != 0 && !status.is_symlink() {
                // Changing the owner clears set-user-ID bits.
                fs::set_permissions(entry.path(), status.permissions())?;
            }
        }
        if status.is_dir() {
            adopt_below(&entry.path(), former)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_only_ordinary_mac_accounts() {
        assert_eq!(parse("quiet bolt.user=501:20 x"), Some((501, 20)));
        for bad in [
            "",
            "bolt.user=",
            "bolt.user=0:0",
            "bolt.user=501",
            "bolt.user=100001:20",
            "bolt.user=501:0",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }
}
