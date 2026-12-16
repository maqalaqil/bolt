//! The socket can use Bolt volumes. Host directories require an explicit
//! grant from the daemon owner, even when the client asks for read-only access.
use crate::{
    handover::{Identity, Trusted},
    mounts::{self, grants, Mount},
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    ffi::OsString,
    fs::{self, File},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
};

#[derive(Default)]
pub(super) struct Shares {
    directories: Vec<(PathBuf, bool)>,
    /// Set for the default socket of the store. It also accepts what the
    /// owner allowed and what a native command shows.
    native: Option<Trusted>,
    /// The files that came with the request at hand.
    shown: Vec<Identity>,
}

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
                Some("--allow-bind") => false,
                Some("--allow-bind-ro") => true,
                _ => bail!("expected --no-standby, --allow-bind DIR or --allow-bind-ro DIR"),
            };
            ensure!(
                shares.directories.len() < 64,
                "at most 64 shared directories"
            );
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
                    .directories
                    .iter()
                    .all(|(p, _)| !path.starts_with(p) && !p.starts_with(&path)),
                "shared directories must not overlap"
            );
            shares.directories.push((path, read_only));
        }
        if !shares.directories.is_empty() {
            fs::create_dir_all(base)?;
            let store = base.canonicalize()?;
            let parent = socket
                .parent()
                .context("missing socket directory")?
                .canonicalize()?;
            for (root, _) in &shares.directories {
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

    pub(super) fn trust(&mut self, native: Trusted) {
        self.native = Some(native);
    }

    pub(super) fn native(&self) -> Option<&Trusted> {
        self.native.as_ref()
    }

    /// Note which files a native command sent with the request at hand.
    pub(super) fn show(&mut self, client: &UnixStream, files: &[File]) -> Result<()> {
        if let (Some(native), false) = (&self.native, files.is_empty()) {
            self.shown = native.identities(client, files)?;
        }
        Ok(())
    }

    pub(super) fn forget(&mut self) {
        self.shown.clear();
    }

    /// Refuse host paths that nobody shared with the clients of this server.
    pub(super) fn authorize(&self, store: &Path, entries: &mut [Mount]) -> Result<()> {
        if entries.iter().all(|e| e.volume_name().is_some()) {
            return Ok(());
        }
        let allowed = match self.native {
            Some(_) => grants::read(store)?,
            None => Vec::new(),
        };
        let store = store.canonicalize()?;
        for entry in entries.iter_mut().filter(|e| e.volume_name().is_none()) {
            let refused = self.refusal(entry, &allowed);
            // A native command showed this file now, or when it made the
            // container. Say nothing about the file to anybody else.
            let known =
                self.native.is_some() && (entry.expected().is_some() || !self.shown.is_empty());
            if let (Some(reason), false) = (&refused, known) {
                bail!("{reason}");
            }
            // Validate before fetching images or acquiring any volume leases.
            // The runtime walks the path again using O_NOFOLLOW at mount time.
            let Some(reason) = refused else {
                if entry.open_bind(&store).is_err() {
                    // The owner allows whatever is at this path now.
                    entry.expect_anything();
                    entry.open_bind(&store)?;
                }
                continue;
            };
            let source = entry.open_bind(&store)?;
            if entry.expected().is_none() {
                let identity = Identity::of(&source)?;
                ensure!(self.shown.contains(&identity), "{reason}");
                entry.expect(identity);
            }
        }
        Ok(())
    }

    /// Why a path may not be mounted by its name alone.
    fn refusal(&self, entry: &Mount, allowed: &[grants::Grant]) -> Option<String> {
        let path = Path::new(entry.source());
        let shared = self
            .directories
            .iter()
            .find(|(root, _)| path.starts_with(root));
        if shared.is_some_and(|(_, read_only)| !read_only || entry.read_only())
            || allowed.iter().any(|grant| grant.permits(entry))
        {
            return None;
        }
        Some(if self.native.is_some() {
            let option = if entry.read_only() { " --ro" } else { "" };
            let path = quoted(entry.source());
            format!("host path is not shared with Docker clients. Its owner can allow it once with: bolt bind allow{option} {path}")
        } else if shared.is_some() {
            "shared directory requires a read-only mount".into()
        } else {
            "bind source is not shared by this server, see --allow-bind or --allow-bind-ro".into()
        })
    }
}

/// A path as one word of a shell command.
fn quoted(path: &str) -> String {
    let plain = |c: char| c.is_alphanumeric() || "/._-+=@%".contains(c);
    if path.chars().any(char::is_control) {
        "DIR".into()
    } else if path.chars().all(plain) {
        path.into()
    } else {
        format!("'{}'", path.replace('\'', r"'\''"))
    }
}

fn short(spec: &str) -> Result<Mount> {
    let mut fields = spec.split(':');
    let source = fields.next().unwrap();
    let target = fields
        .next()
        .context("anonymous volumes are unsupported, specify NAME:/target")?;
    let mut mode = None;
    let mut nocopy = false;
    if let Some(options) = fields.next() {
        for option in options.split(',') {
            match option {
                "ro" | "rw" if mode.is_none() => mode = Some(option == "ro"),
                "nocopy" if !nocopy && !source.starts_with('/') => nocopy = true,
                _ => bail!("unsupported or duplicate bind option {option:?}"),
            }
        }
    }
    ensure!(fields.next().is_none(), "unexpected bind field");
    mounts::new(source, target, mode.unwrap_or(false))
}

fn local_driver(value: &Value) -> Result<()> {
    for (key, value) in value.as_object().context("expected DriverConfig object")? {
        match key.as_str() {
            "Name" if value == "local" || value == "" => {}
            "Options" if value.as_object().is_some_and(|v| v.is_empty()) => {}
            _ => bail!("unsupported volume driver option {key:?}"),
        }
    }
    Ok(())
}

fn structured(value: &Value) -> Result<Mount> {
    let object = value.as_object().context("expected mount object")?;
    let kind = value["Type"].as_str().context("missing mount type")?;
    let source = value["Source"]
        .as_str()
        .context("missing mount source, anonymous volumes are unsupported")?;
    let target = value["Target"].as_str().context("missing mount target")?;
    match kind {
        "bind" => ensure!(source.starts_with('/'), "bind source must be absolute"),
        "volume" => mounts::validate_name(source)?,
        _ => bail!("unsupported mount type {kind:?}"),
    }
    let mut read_only = false;
    for (key, value) in object {
        match key.as_str() {
            "Type" | "Source" | "Target" => {}
            "ReadOnly" => read_only = value.as_bool().context("ReadOnly must be boolean")?,
            "BindOptions" if kind == "bind" => {
                for (key, value) in value.as_object().context("expected BindOptions object")? {
                    match key.as_str() {
                        "Propagation" if value == "rprivate" || value == "" => {}
                        "NonRecursive" if value == true => {}
                        "CreateMountpoint" if value == false => {}
                        _ => bail!("unsupported bind option {key:?}"),
                    }
                }
            }
            "VolumeOptions" if kind == "volume" => {
                for (key, value) in value.as_object().context("expected VolumeOptions object")? {
                    match key.as_str() {
                        "NoCopy" if value == true => {}
                        "DriverConfig" => local_driver(value)?,
                        _ => bail!("unsupported volume option {key:?}"),
                    }
                }
            }
            _ => bail!("unsupported mount field {key:?}"),
        }
    }
    mounts::new(source, target, read_only)
}

/// Keep the original Docker spelling for inspect and report the effective
/// locations separately. Unmounted jobs don't allocate any of this state.
#[derive(Debug, Default)]
pub(super) struct Info {
    pub(super) binds: Vec<Value>,
    pub(super) mounts: Vec<Value>,
    pub(super) points: Vec<Value>,
    leases: Vec<File>,
}

impl Info {
    pub(super) fn parse(host: &Value, entries: &mut Vec<Mount>) -> Result<Option<Box<Self>>> {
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
        let binds = array("Binds")?;
        let mounts = array("Mounts")?;
        if binds.is_empty() && mounts.is_empty() {
            return Ok(None);
        }
        ensure!(
            binds.len() + mounts.len() <= 64,
            "at most 64 mounts per job"
        );
        for bind in binds {
            entries.push(short(
                bind.as_str()
                    .context("expected string bind specification")?,
            )?);
        }
        for value in mounts {
            entries.push(structured(value)?);
        }
        mounts::validate(entries)?;
        Ok(Some(Box::new(Self {
            binds: binds.to_owned(),
            mounts: mounts.to_owned(),
            ..Self::default()
        })))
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
                "Propagation":if volume.is_some() {""} else {"rprivate"}
            }));
        }
        Ok(())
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
            json!({"Type":"volume","Target":"/data"}),
            json!({"Type":"volume","Source":"v","Target":"/data","ReadOnly":1}),
            json!({"Type":"bind","Source":"/src","Target":"/data","VolumeOptions":{}}),
            json!({"Type":"bind","Source":"/src","Target":"/data","BindOptions":{"Propagation":"shared"}}),
            json!({"Type":"volume","Source":"v","Target":"/data","VolumeOptions":{"DriverConfig":{"Name":"other"}}}),
            json!({"Type":"volume","Source":"v","Target":"/data","VolumeOptions":{"Subpath":"x"}}),
            json!({"Type":"volume","Source":"v","Target":"/data","Unknown":false}),
        ] {
            assert!(structured(&value).is_err(), "{value}");
        }
        for spec in [
            "cache",
            ":/dest",
            "/src:/t:nocopy",
            "v:/t:ro,rw",
            "v:/t:ro,ro",
            "v:/t:nocopy,nocopy",
            "v:/t:z",
            "v:/t:",
        ] {
            assert!(short(spec).is_err(), "{spec}");
        }
    }

    #[test]
    fn commands_in_messages_can_be_pasted() {
        assert_eq!(quoted("/srv/data-1"), "/srv/data-1");
        assert_eq!(quoted("/srv/my data"), "'/srv/my data'");
        assert_eq!(quoted("/a'; b"), r"'/a'\''; b'");
        assert_eq!(quoted("/a\n/b"), "DIR");
    }

    #[test]
    fn structured_paths_retain_delimiters_and_targets_are_unique() -> Result<()> {
        let spec = json!({"Type":"bind","Source":"/work/a,b:c","Target":"/dest","ReadOnly":true});
        assert_eq!(
            structured(&spec)?,
            mounts::new("/work/a,b:c", "/dest", true)?
        );
        let host = json!({"Binds":["data:/dest/"],"Mounts":[spec]});
        assert!(Info::parse(&host, &mut Vec::new()).is_err());
        Ok(())
    }
}
