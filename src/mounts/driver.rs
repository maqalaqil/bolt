//! Options of Docker's local volume driver: a named volume that shows a
//! folder of the host, or an NFS export that the host has mounted.
//!
//! Each job attaches the folder in its own mount namespace, so nothing stays
//! mounted on the host. It passes the same checks as a bind mount.
use super::{bind, metadata::Kind, spec::clean_path, BindOptions, Mount, VolumeLabels};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    path::{Path, PathBuf},
};

/// Settings that only the host's own NFS mount decides.
const NFS_SETTINGS: [&str; 34] = [
    "acdirmax",
    "acdirmin",
    "ac",
    "acl",
    "acregmax",
    "acregmin",
    "actimeo",
    "async",
    "bg",
    "fg",
    "hard",
    "intr",
    "lock",
    "lookupcache",
    "minorversion",
    "mountport",
    "mountproto",
    "nconnect",
    "nfsvers",
    "noac",
    "noacl",
    "nocto",
    "nolock",
    "noresvport",
    "port",
    "proto",
    "rdirplus",
    "relatime",
    "retrans",
    "rsize",
    "soft",
    "timeo",
    "vers",
    "wsize",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Device {
    Folder(String),
    Nfs { server: String, export: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Driver {
    device: Device,
    read_only: bool,
}

/// What the API server has allowed for a volume. The job uses exactly this.
/// A container record keeps it, so a restored container uses the same.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Approved {
    driver: Option<Driver>,
    folder: Option<Mount>,
}

/// Check the options of a new volume. No options mean an ordinary one.
pub(crate) fn validate(options: &VolumeLabels) -> Result<()> {
    parse(options).map(drop)
}

fn parse(options: &VolumeLabels) -> Result<Option<Driver>> {
    if options.is_empty() {
        return Ok(None);
    }
    for key in options.keys() {
        match key.as_str() {
            "type" | "device" | "o" => {}
            "size" => {
                bail!("the size of a volume cannot be limited, because that needs a disk quota")
            }
            _ => bail!("invalid volume option {key:?}, expected type, o or device"),
        }
    }
    let value = |key: &str| {
        options
            .get(key)
            .map(String::as_str)
            .filter(|value| !value.is_empty())
            .with_context(|| format!("missing required volume option {key:?}"))
    };
    let (kind, device) = (value("type")?, value("device")?);
    let settings = options.get("o").map_or("", String::as_str);
    let settings = settings.split(',').filter(|setting| !setting.is_empty());
    match kind {
        "none" | "bind" => folder(device, settings),
        "nfs" | "nfs4" => nfs(device, settings),
        "tmpfs" => bail!(
            "a volume in memory would need one mount shared by all containers. Use --tmpfs or --mount type=tmpfs instead"
        ),
        _ => bail!(
            "volume type {kind:?} needs a host administrator. Mount it on the host and use type=none, o=bind and device=/the/folder"
        ),
    }
    .map(Some)
}

fn folder<'a>(device: &str, settings: impl Iterator<Item = &'a str>) -> Result<Driver> {
    ensure!(
        device.starts_with('/'),
        "expected an absolute path as the device of a volume"
    );
    let (mut bound, mut read_only) = (false, false);
    for setting in settings {
        match setting {
            "bind" | "rbind" => bound = true,
            "ro" => read_only = true,
            "rw" => read_only = false,
            // Always in effect, as for every mount of a host folder.
            "nosuid" | "nodev" => {}
            "private" | "rprivate" => {}
            "slave" | "rslave" | "shared" | "rshared" => bail!(
                "a volume cannot use {setting}. Mount the folder itself with bind-propagation=rslave"
            ),
            _ => bail!("unsupported volume mount option {setting:?}"),
        }
    }
    ensure!(
        bound,
        "expected o=bind for a volume that shows a host folder"
    );
    Ok(Driver {
        device: Device::Folder(clean_path(device)?),
        read_only,
    })
}

fn nfs<'a>(device: &str, settings: impl Iterator<Item = &'a str>) -> Result<Driver> {
    let (host, export) = device
        .split_once(":/")
        .context("expected SERVER:/PATH or :/PATH as the device of an NFS volume")?;
    // It is looked up below a mount of the host, which it must not leave.
    ensure!(
        !export.split('/').any(|part| part == ".."),
        "the export of an NFS volume cannot contain \"..\""
    );
    let (mut server, mut read_only) = ((!host.is_empty()).then_some(host), false);
    for setting in settings {
        let (key, value) = setting.split_once('=').unwrap_or((setting, ""));
        match key {
            "addr" => {
                ensure!(!value.is_empty(), "missing NFS server address");
                server = server.or(Some(value));
            }
            "ro" => read_only = true,
            "rw" => read_only = false,
            "nosuid" | "nodev" => {}
            _ if NFS_SETTINGS.contains(&key) => {}
            _ => bail!("unsupported NFS option {setting:?}"),
        }
    }
    Ok(Driver {
        device: Device::Nfs {
            server: server
                .context("missing addr=SERVER for the NFS volume")?
                .into(),
            export: format!("/{}", export.trim_matches('/')),
        },
        read_only,
    })
}

impl Driver {
    /// The bind mount that stands for the volume at the place of `m`.
    fn folder(&self, m: &Mount) -> Result<Mount> {
        let source = match &self.device {
            Device::Folder(path) => path.clone(),
            Device::Nfs { server, export } => {
                let table = bind::mount_table()?;
                let path = host_mount(&table, server, export).with_context(|| {
                    format!(
                        "mounting NFS needs a host administrator. Mount {server}:{export} on the host, and Bolt uses it for this volume"
                    )
                })?;
                path.into_os_string()
                    .into_string()
                    .ok()
                    .context("expected a UTF-8 mount point")?
            }
        };
        Ok(Mount {
            source,
            read_only: self.read_only || m.read_only,
            bind: BindOptions::default(),
            ..m.clone()
        })
    }
}

/// Where the host has mounted an NFS export, or a folder above it.
fn host_mount(table: &str, server: &str, export: &str) -> Option<PathBuf> {
    let host = |text: &str| {
        text.trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase()
    };
    bind::filesystems(table)
        .filter(|mount| matches!(mount.kind, "nfs" | "nfs4") && mount.root == Path::new("/"))
        .filter_map(|mount| {
            let device = mount.device.to_str()?;
            let (found, path) = device.rsplit_once(":/")?;
            let rest = Path::new(export)
                .strip_prefix(format!("/{}", path.trim_end_matches('/')))
                .ok()?;
            let address = mount
                .options
                .split(',')
                .find_map(|option| option.strip_prefix("addr="));
            let same = host(found) == host(server)
                || address.is_some_and(|address| host(address) == host(server));
            same.then(|| (rest.components().count(), mount.place.join(rest)))
        })
        .min_by_key(|(depth, _)| *depth)
        // Joining an empty rest would leave a slash at the end.
        .map(|(_, path)| path.components().collect())
}

/// The folder behind a volume, for a caller that has to approve it. A volume
/// that does not exist yet will have the options of the mount.
pub(crate) fn describe(store: &Path, m: &Mount) -> Result<Option<Mount>> {
    driver_of(store, m)?
        .map(|driver| driver.folder(m))
        .transpose()
}

fn driver_of(store: &Path, m: &Mount) -> Result<Option<Driver>> {
    let name = m.volume_name().context("expected a volume")?;
    let exists = super::private_dir(&store.join("volumes").join(name), false).is_ok();
    if exists {
        parse(&Kind::Options.read(store, name)?)
    } else {
        parse(&m.options)
    }
}

impl Mount {
    /// Use this folder for the volume, or none, and nothing else.
    pub(crate) fn approve(&mut self, store: &Path, folder: Option<Mount>) -> Result<()> {
        self.approved = Some(Box::new(Approved {
            driver: driver_of(store, self)?,
            folder,
        }));
        Ok(())
    }
}

/// Open the folder behind a volume that the job holds. `None` means that the
/// volume keeps its files in the store.
pub(super) fn open(store: &Path, m: &Mount) -> Result<Option<(File, PathBuf, Mount)>> {
    let name = m.volume_name().context("expected a volume")?;
    let driver = parse(&Kind::Options.read(store, name)?)?;
    let folder = match &m.approved {
        Some(approved) => {
            // Somebody may have replaced the volume before this job held it.
            ensure!(
                approved.driver == driver,
                "volume {name:?} was replaced by one with other options"
            );
            approved.folder.clone()
        }
        None => driver.map(|driver| driver.folder(m)).transpose()?,
    };
    let Some(folder) = folder else {
        return Ok(None);
    };
    let (source, path) =
        bind::open(&folder, store).with_context(|| format!("opening volume {name:?}"))?;
    ensure!(
        source.metadata()?.is_dir(),
        "the device of volume {name:?} is not a folder"
    );
    Ok(Some((source, path, folder)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(pairs: &[(&str, &str)]) -> VolumeLabels {
        pairs
            .iter()
            .map(|(key, value)| ((*key).into(), (*value).into()))
            .collect()
    }

    #[test]
    fn only_folders_and_nfs_exports_are_accepted() -> Result<()> {
        assert!(parse(&VolumeLabels::new())?.is_none());
        let found = parse(&options(&[
            ("type", "none"),
            ("o", "bind,ro,rprivate"),
            ("device", "/srv//data/"),
        ]))?
        .unwrap();
        assert_eq!(found.device, Device::Folder("/srv/data".into()));
        assert!(found.read_only);
        for (device, settings) in [
            ("nas:/export/a", "rw,nfsvers=4,soft"),
            (":/export/a/", "addr=nas,nolock"),
        ] {
            let found = parse(&options(&[
                ("type", "nfs"),
                ("o", settings),
                ("device", device),
            ]))?;
            assert_eq!(
                found.unwrap().device,
                Device::Nfs {
                    server: "nas".into(),
                    export: "/export/a".into()
                }
            );
        }
        for pairs in [
            &[("foo", "bar")][..],
            &[("type", "none")],
            &[("o", "bind"), ("device", "/a")],
            &[("type", "none"), ("device", "/a")],
            &[("type", "none"), ("o", "ro"), ("device", "/a")],
            &[("type", "none"), ("o", "bind"), ("device", "a")],
            &[("type", "none"), ("o", "bind"), ("device", "/")],
            &[("type", "none"), ("o", "bind"), ("device", "/proc")],
            &[("type", "none"), ("o", "bind"), ("device", "/a/../proc/1")],
            &[("type", "none"), ("o", "bind,noexec"), ("device", "/a")],
            &[("type", "none"), ("o", "bind,rslave"), ("device", "/a")],
            &[("type", "nfs"), ("device", ":/a")],
            &[("type", "nfs"), ("o", "addr="), ("device", ":/a")],
            &[("type", "nfs"), ("o", "addr=nas,odd"), ("device", ":/a")],
            &[("type", "nfs"), ("o", "addr=nas"), ("device", "a")],
            &[("type", "nfs"), ("device", "nas:/..")],
            &[("type", "nfs"), ("device", "nas:/a/../../b")],
            &[("type", "tmpfs"), ("device", "tmpfs")],
            &[("type", "ext4"), ("device", "/dev/sda1")],
            &[("size", "10m")],
        ] {
            assert!(validate(&options(pairs)).is_err(), "{pairs:?}");
        }
        Ok(())
    }

    const TABLE: &str = "\
21 1 8:1 / / rw shared:1 - ext4 /dev/sda1 rw
40 21 0:50 / /mnt/nas\\040one rw shared:9 - nfs4 NAS:/export rw,vers=4.2,addr=10.0.0.5
41 21 0:51 / /mnt/deep rw - nfs NAS:/export/deep rw,addr=10.0.0.5
42 21 0:52 /part /mnt/part rw - nfs other:/x rw,addr=10.0.0.6
43 21 0:53 / /mnt/fake rw - fuse.sshfs evil:/export rw
44 21 0:54 / /mnt/all rw - nfs4 [fd00::1]:/ rw,addr=fd00::1
";

    #[test]
    fn exports_are_found_among_the_mounts_of_the_host() {
        for (server, export, place) in [
            ("nas", "/export", Some("/mnt/nas one")),
            ("10.0.0.5", "/export/a/b", Some("/mnt/nas one/a/b")),
            ("nas", "/export/deep/x", Some("/mnt/deep/x")),
            ("nas", "/exported", None),
            ("nas", "/", None),
            ("other", "/x", None),
            ("evil", "/export", None),
            ("fd00::1", "/data", Some("/mnt/all/data")),
            ("[fd00::1]", "/", Some("/mnt/all")),
        ] {
            assert_eq!(
                host_mount(TABLE, server, export).as_deref(),
                place.map(Path::new),
                "{server}:{export}"
            );
        }
    }
}
