//! The socket can use Bolt volumes. Host directories require an explicit
//! grant from the daemon owner, even when the client asks for read-only access.
use crate::mounts::{self, BindOptions, Mount};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::{
    ffi::OsString,
    fs::{self, File},
    path::{Path, PathBuf},
};

#[derive(Default)]
pub(super) struct Shares {
    folders: Vec<(PathBuf, bool)>,
    /// This server's socket, if containers may have it.
    engine: Option<PathBuf>,
    /// Exact proxy paths a VM host uses for this same endpoint.
    aliases: Vec<PathBuf>,
}

/// Where Docker's clients expect the socket inside and outside a container.
const USUAL_SOCKETS: [&str; 2] = ["/var/run/docker.sock", "/run/docker.sock"];

impl Shares {
    pub(super) fn parse(
        base: &Path,
        socket: &Path,
        mut args: impl Iterator<Item = OsString>,
    ) -> Result<(Self, bool)> {
        let mut standby = true;
        let mut shares = Self::default();
        while let Some(flag) = args.next() {
            let read_only = match flag.to_str() {
                Some("--no-standby") => {
                    ensure!(standby, "duplicate --no-standby option");
                    standby = false;
                    continue;
                }
                Some("--allow-api-socket") => {
                    ensure!(
                        shares.engine.is_none(),
                        "duplicate --allow-api-socket option"
                    );
                    shares.engine = Some(socket.to_owned());
                    continue;
                }
                Some("--api-socket-alias") => {
                    let path = args.next().context("missing API socket alias")?;
                    let path = path.to_str().context("expected a UTF-8 API socket alias")?;
                    ensure!(
                        path.ends_with("/docker.sock")
                            && mounts::new(path, "/socket", false)?.source() == path,
                        "expected a clean absolute path ending in /docker.sock"
                    );
                    ensure!(shares.aliases.len() < 2, "at most two API socket aliases");
                    shares.aliases.push(path.into());
                    continue;
                }
                Some("--allow-bind") => false,
                Some("--allow-bind-ro") => true,
                _ => bail!("expected --no-standby, --allow-api-socket, --allow-bind DIR or --allow-bind-ro DIR"),
            };
            ensure!(shares.folders.len() < 64, "at most 64 shared directories");
            let path = args.next().context("missing shared directory")?;
            let name = path.to_str().context("expected a UTF-8 shared directory")?;
            ensure!(
                name.starts_with('/'),
                "expected an absolute shared directory"
            );
            // Use the same reserved-path and component rules as the runtime.
            let path = PathBuf::from(mounts::new(name, "/share", read_only)?.source());
            ensure!(
                shares
                    .folders
                    .iter()
                    .all(|(p, _)| !path.starts_with(p) && !p.starts_with(&path)),
                "shared directories must not overlap"
            );
            shares.folders.push((path, read_only));
        }
        ensure!(
            shares.aliases.is_empty() || shares.engine.is_some(),
            "--api-socket-alias requires --allow-api-socket"
        );
        if !shares.folders.is_empty() {
            fs::create_dir_all(base)?;
            let store = base.canonicalize()?;
            let parent = socket
                .parent()
                .context("missing socket directory")?
                .canonicalize()?;
            for (root, _) in &shares.folders {
                ensure!(
                    !parent.starts_with(root),
                    "a shared directory would expose the API socket"
                );
                // A granted file would stay granted only until it is replaced.
                ensure!(
                    mounts::bind_source(root, &store)?.metadata()?.is_dir(),
                    "expected a shared directory"
                );
            }
        }
        Ok((shares, standby))
    }

    pub(super) fn exposes_proxy(&self) -> bool {
        !self.aliases.is_empty()
    }

    /// The server's own socket, if the source names it and it is granted. The
    /// usual path of Docker's socket means it too, unless something is there.
    fn engine_at(&self, source: &Path) -> Result<Option<PathBuf>> {
        let Some(socket) = &self.engine else {
            return Ok(None);
        };
        let socket = socket.canonicalize().context("finding the API socket")?;
        // VirtioFS cannot forward a Unix socket. Only the daemon owner may
        // name the host proxy. Never open it, its parent, or a lookalike.
        if self.aliases.iter().any(|alias| alias == source) {
            return Ok(Some(socket));
        }
        let found = match source.canonicalize() {
            Ok(path) => path == socket,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                USUAL_SOCKETS.iter().any(|usual| Path::new(usual) == source)
            }
            Err(_) => false,
        };
        Ok(found.then_some(socket))
    }

    /// Replace each source by its real path and check that one.
    pub(super) fn authorize(&self, store: &Path, entries: &mut [Mount]) -> Result<()> {
        for entry in entries {
            if entry.volume_name().is_some() {
                // A volume can show a folder, which needs a grant as well.
                let mut folder = mounts::driver::describe(store, entry)?;
                if let Some(folder) = &mut folder {
                    self.authorize(store, std::slice::from_mut(folder))
                        .with_context(|| format!("using volume {:?}", entry.source()))?;
                }
                entry.approve(store, folder)?;
                continue;
            }
            let Some(written) = entry.bind() else {
                continue;
            };
            if let Some(socket) = self.engine_at(written)? {
                let socket = socket.to_str().context("expected a UTF-8 socket path")?;
                entry.pin_engine(socket.to_owned());
                continue;
            }
            let (path, exists) = mounts::locate(written)?;
            // A container must not move its own mount to another place.
            ensure!(
                !entry.pinned() || path == written,
                "bind source {written:?} now leads to {path:?}"
            );
            let (_, read_only) = self
                .folders
                .iter()
                .find(|(root, _)| path.starts_with(root))
                .context(
                    "bind source is not shared by this server, see --allow-bind or --allow-bind-ro",
                )?;
            ensure!(
                !read_only || entry.read_only(),
                "shared directory requires a read-only mount"
            );
            // Validate before fetching images or acquiring any volume leases.
            // The runtime walks the path again using O_NOFOLLOW at mount time.
            if !exists {
                ensure!(
                    entry.creates_source() && !read_only,
                    "bind source {path:?} does not exist"
                );
                // Only folders below the share, which itself exists, are made.
                mounts::walk(File::open("/")?, &path, true).context("creating bind source")?;
            }
            mounts::bind_source(&path, &store.canonicalize()?)?;
            entry.pin(path.to_str().context("expected a UTF-8 path")?.to_owned());
        }
        Ok(())
    }
}

fn local_driver(value: &Value) -> Result<mounts::VolumeLabels> {
    let mut options = mounts::VolumeLabels::new();
    for (key, value) in value.as_object().context("expected DriverConfig object")? {
        match key.as_str() {
            "Name" if value == "local" || value == "" => {}
            "Options" if value.is_null() => {}
            "Options" => {
                options = serde_json::from_value(value.clone())
                    .context("expected string volume options")?;
            }
            _ => bail!("unsupported volume driver option {key:?}"),
        }
    }
    Ok(options)
}

fn structured(value: &Value) -> Result<Mount> {
    let object = value.as_object().context("expected mount object")?;
    let kind = value["Type"].as_str().context("missing mount type")?;
    let source = match &value["Source"] {
        Value::Null => "",
        source => source.as_str().context("mount source must be a string")?,
    };
    let target = value["Target"].as_str().context("missing mount target")?;
    match kind {
        "bind" => ensure!(source.starts_with('/'), "bind source must be absolute"),
        "volume" if source.is_empty() => {}
        "volume" => mounts::validate_name(source)?,
        "tmpfs" => ensure!(source.is_empty(), "a tmpfs mount has no source"),
        _ => bail!("unsupported mount type {kind:?}"),
    }
    let (mut read_only, mut nocopy) = (false, false);
    let (mut size, mut mode) = (None, None);
    let (mut bind, mut recursion, mut readonly_forced) = (BindOptions::default(), "enabled", false);
    let (mut labels, mut subpath) = (mounts::VolumeLabels::new(), None);
    let mut options = mounts::VolumeLabels::new();
    for (key, value) in object {
        match key.as_str() {
            "Type" | "Source" | "Target" => {}
            // docker-java includes nulls for unset fields, even the options
            // of other mount kinds. Reject real values of the wrong kind.
            "ReadOnly" | "Consistency" | "BindOptions" | "VolumeOptions" | "TmpfsOptions"
            | "ImageOptions"
                if value.is_null() => {}
            "ReadOnly" => read_only = value.as_bool().context("ReadOnly must be boolean")?,
            "Consistency" => {
                mounts::without_effect(value.as_str().context("Consistency must be a string")?)?;
            }
            "BindOptions" if kind == "bind" => {
                for (key, value) in value.as_object().context("expected BindOptions object")? {
                    match key.as_str() {
                        "Propagation" => {
                            let mode = value.as_str().context("Propagation must be a string")?;
                            bind.propagation(mode)?;
                        }
                        "NonRecursive" if value == true => recursion = "disabled",
                        "ReadOnlyNonRecursive" if value == true => recursion = "writable",
                        "ReadOnlyForceRecursive" if value == true => readonly_forced = true,
                        "NonRecursive" | "ReadOnlyNonRecursive" | "ReadOnlyForceRecursive"
                            if value == false => {}
                        "CreateMountpoint" => {
                            bind.create = value
                                .as_bool()
                                .context("CreateMountpoint must be boolean")?;
                        }
                        _ => bail!("unsupported bind option {key:?}"),
                    }
                }
            }
            "VolumeOptions" if kind == "volume" => {
                for (key, value) in value.as_object().context("expected VolumeOptions object")? {
                    match key.as_str() {
                        "NoCopy" => {
                            nocopy = value.as_bool().context("NoCopy must be boolean")?;
                        }
                        "DriverConfig" => options = local_driver(value)?,
                        "Subpath" if value == "" => {}
                        "Subpath" => {
                            subpath = Some(value.as_str().context("Subpath must be a string")?);
                        }
                        "Labels" => {
                            labels = serde_json::from_value(value.clone())
                                .context("expected string labels")?;
                        }
                        _ => bail!("unsupported volume option {key:?}"),
                    }
                }
            }
            "TmpfsOptions" if kind == "tmpfs" => {
                for (key, value) in value.as_object().context("expected TmpfsOptions object")? {
                    let number = value
                        .as_u64()
                        .with_context(|| format!("expected a number for {key}"))?;
                    match key.as_str() {
                        "SizeBytes" => size = Some(number),
                        // The API sends the bits, not octal digits.
                        "Mode" => mode = Some(u32::try_from(number)?),
                        _ => bail!("unsupported tmpfs option {key:?}"),
                    }
                }
            }
            _ => bail!("unsupported mount field {key:?}"),
        }
    }
    if kind == "tmpfs" {
        return mounts::memory(target, mounts::Tmpfs::new(read_only, size, mode)?);
    }
    let mount = if source.is_empty() {
        mounts::anonymous(target, read_only)?
    } else {
        mounts::new(source, target, read_only)?
    };
    if kind == "bind" {
        if readonly_forced {
            ensure!(recursion == "enabled", "conflicting recursive bind options");
            recursion = "readonly";
        }
        bind.recursion(recursion, read_only)?;
        return Ok(mount.with_bind(bind));
    }
    let mount = mount.with_labels(labels)?.with_options(options)?;
    let mount = match subpath {
        Some(path) => mount.with_subpath(path)?,
        None => mount,
    };
    Ok(if nocopy { mount.without_copy() } else { mount })
}

/// Keep the original Docker spelling for inspect and report the effective
/// locations separately. Unmounted jobs don't allocate any of this state.
#[derive(Debug, Default)]
pub(super) struct Info {
    pub(super) volumes: Map<String, Value>,
    pub(super) tmpfs: Map<String, Value>,
    pub(super) others: Vec<Value>,
    pub(super) binds: Vec<Value>,
    pub(super) mounts: Vec<Value>,
    pub(super) points: Vec<Value>,
    leases: Vec<File>,
}

impl Info {
    pub(super) fn parse(body: &Value, entries: &mut Vec<Mount>) -> Result<Option<Box<Self>>> {
        let host = &body["HostConfig"];
        let map = |value: &Value, name: &str| match value {
            Value::Null => Ok(Map::new()),
            Value::Object(map) => Ok(map.clone()),
            _ => bail!("expected {name} object"),
        };
        let volumes = map(&body["Volumes"], "Volumes")?;
        let tmpfs = map(&host["Tmpfs"], "Tmpfs")?;
        if let Some(driver) = host.get("VolumeDriver") {
            ensure!(
                driver == "local" || driver == "",
                "only local volumes are supported"
            );
        }
        let array = |key: &str| -> Result<&[Value]> {
            match host.get(key) {
                None | Some(Value::Null) => Ok(&[]),
                Some(Value::Array(array)) => Ok(array),
                _ => bail!("expected {key} array"),
            }
        };
        let others = array("VolumesFrom")?;
        let binds = array("Binds")?;
        let mounts = array("Mounts")?;
        let count = binds.len() + mounts.len() + volumes.len() + tmpfs.len() + others.len();
        if count == 0 {
            return Ok(None);
        }
        ensure!(count <= 64, "at most 64 mounts per job");
        for bind in binds {
            entries.push(mounts::parse(
                bind.as_str()
                    .context("expected string bind specification")?,
            )?);
        }
        for value in mounts {
            entries.push(structured(value)?);
        }
        for (target, options) in &tmpfs {
            let options = options.as_str().context("expected string tmpfs options")?;
            entries.push(mounts::memory(target, mounts::Tmpfs::parse(options)?)?);
        }
        for (target, options) in &volumes {
            ensure!(
                options.as_object().is_some_and(Map::is_empty),
                "expected an empty object for each volume"
            );
            mounts::anonymous(target, false)?;
        }
        mounts::validate(entries)?;
        Ok(Some(Box::new(Self {
            volumes,
            tmpfs,
            others: others.to_owned(),
            binds: binds.to_owned(),
            mounts: mounts.to_owned(),
            ..Self::default()
        })))
    }

    /// The containers named in `VolumesFrom`, and whether to only read.
    pub(super) fn others(&self) -> impl Iterator<Item = Result<(&str, bool)>> {
        self.others.iter().map(|value| {
            let value = value.as_str().context("expected string VolumesFrom")?;
            Ok(match value.rsplit_once(':') {
                None => (value, false),
                Some((name, "rw")) => (name, false),
                Some((name, "ro")) => (name, true),
                Some((_, mode)) => bail!("unsupported VolumesFrom mode {mode:?}"),
            })
        })
    }

    /// The declared targets come last, as every other mount wins over them.
    pub(super) fn declare(&self, entries: &mut Vec<Mount>) -> Result<()> {
        mounts::declare(entries, self.volumes.keys().map(String::as_str))
    }

    // Keep leases through removal, even for created and stopped jobs. This
    // protects the volume from a second Bolt CLI or daemon using the store.
    pub(super) fn prepare(
        &mut self,
        base: &Path,
        entries: &[Mount],
        on_create: impl FnMut(&str),
    ) -> Result<()> {
        let store = base.canonicalize()?.join("volumes");
        self.leases = mounts::hold_volumes_with(base, entries, on_create)?;
        for entry in entries {
            if entry.tmpfs().is_some() {
                // Docker lists those of HostConfig.Tmpfs only over there.
                if !self.lists(entry) {
                    self.points.push(json!({
                        "Type":"tmpfs", "Source":"",
                        "Destination":entry.target().to_string_lossy(),
                        "Mode":"", "RW":!entry.read_only(), "Propagation":""
                    }));
                }
                continue;
            }
            let volume = entry.volume_name();
            let path =
                volume.map_or_else(|| PathBuf::from(entry.source()), |name| store.join(name));
            self.points.push(json!({
                "Type":if volume.is_some() {"volume"} else {"bind"},
                "Name":volume.unwrap_or_default(),
                "Source":path.to_string_lossy(),
                "Destination":entry.target().to_string_lossy(),
                "Driver":if volume.is_some() {"local"} else {""},
                "Mode":if entry.read_only() {"ro"} else {"rw"},
                "RW": !entry.read_only(),
                "Propagation":match volume {
                    Some(_) => "",
                    None if entry.follows_host() => "rslave",
                    None => "rprivate",
                }
            }));
        }
        Ok(())
    }

    fn lists(&self, entry: &Mount) -> bool {
        self.tmpfs
            .keys()
            .filter_map(|target| mounts::memory(target, mounts::Tmpfs::default()).ok())
            .any(|mount| mount.target() == entry.target())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_unsupported_mounts_without_normalizing_them_away() {
        for value in [
            json!({"Type":"bind","Source":"relative","Target":"/data"}),
            json!({"Type":"volume","Source":"/workspace","Target":"/data"}),
            json!({"Type":"volume","Source":1,"Target":"/data"}),
            json!({"Type":"bind","Target":"/data"}),
            json!({"Type":"volume","Source":"v","Target":"/data","ReadOnly":1}),
            json!({"Type":"bind","Source":"/src","Target":"/data","VolumeOptions":{}}),
            json!({"Type":"bind","Source":"/src","Target":"/data","BindOptions":{"Propagation":"shared"}}),
            json!({"Type":"volume","Source":"v","Target":"/data","VolumeOptions":{"DriverConfig":{"Name":"other"}}}),
            json!({"Type":"volume","Source":"v","Target":"/data","VolumeOptions":{"Subpath":"../x"}}),
            json!({"Type":"volume","Source":"v","Target":"/data","Unknown":false}),
        ] {
            assert!(structured(&value).is_err(), "{value}");
        }
        for spec in [
            "cache",
            "/proc",
            ":/dest",
            "/src:/t:nocopy",
            "v:/t:ro,rw",
            "v:/t:ro,ro",
            "v:/t:nocopy,nocopy",
            "v:/t:rslave",
            "v:/t:",
        ] {
            assert!(mounts::parse(spec).is_err(), "{spec}");
        }
    }

    #[test]
    fn java_named_volume_ignores_only_known_null_defaults() -> Result<()> {
        let mut spec = json!({"Type":"volume", "Source":"nodes", "Target":"/data",
            "BindOptions":null, "VolumeOptions":null, "TmpfsOptions":null, "ImageOptions":null,
            "Consistency":null, "ReadOnly":null});
        assert_eq!(structured(&spec)?, mounts::new("nodes", "/data", false)?);
        spec["Unknown"] = Value::Null;
        assert!(structured(&spec).is_err());
        spec.as_object_mut().unwrap().remove("Unknown");
        spec["BindOptions"] = json!({"Propagation":"shared"});
        assert!(structured(&spec).is_err());
        Ok(())
    }

    #[test]
    fn structured_paths_retain_delimiters_and_targets_are_unique() -> Result<()> {
        let spec = json!({"Type":"bind","Source":"/work/a,b:c","Target":"/dest","ReadOnly":true});
        assert_eq!(
            structured(&spec)?,
            mounts::new("/work/a,b:c", "/dest", true)?
        );
        let body = json!({"HostConfig":{"Binds":["data:/dest/"],"Mounts":[spec]}});
        assert!(Info::parse(&body, &mut Vec::new()).is_err());
        Ok(())
    }

    #[test]
    fn declared_volumes_yield_to_explicit_mounts() -> Result<()> {
        let mut entries = Vec::new();
        let body = json!({
            "Volumes":{"/data/":{},"/other":{}}, "HostConfig":{"Binds":["cache:/data"]}
        });
        let info = Info::parse(&body, &mut entries)?.unwrap();
        info.declare(&mut entries)?;
        let found: Vec<_> = entries
            .iter()
            .map(|m| (m.target().to_str().unwrap(), m.anonymous()))
            .collect();
        assert_eq!(found, [("/data", false), ("/other", true)]);
        for volumes in [
            json!([]),
            json!({"/a":{"x":1}}),
            json!({"a":{}}),
            json!({"/proc":{}}),
        ] {
            let body = json!({"Volumes":volumes,"HostConfig":{}});
            assert!(Info::parse(&body, &mut Vec::new()).is_err(), "{volumes}");
        }
        Ok(())
    }
}
