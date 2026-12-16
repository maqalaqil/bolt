//! Mounts of a Compose service as options of `bolt run`.
use super::plan::{Notes, Rest};
use crate::mounts::Declared;
use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
};
use yaml_serde::Value;

#[derive(Deserialize)]
pub(super) struct Mount {
    #[serde(rename = "type")]
    kind: String,
    source: Option<String>,
    target: Option<String>,
    #[serde(default)]
    read_only: bool,
    bind: Option<Bind>,
    volume: Option<Volume>,
    tmpfs: Option<Memory>,
    #[serde(flatten)]
    rest: Rest,
}

#[derive(Deserialize)]
struct Bind {
    create_host_path: Option<bool>,
    propagation: Option<String>,
    recursive: Option<String>,
    #[serde(flatten)]
    rest: Rest,
}

#[derive(Deserialize)]
struct Volume {
    #[serde(default)]
    nocopy: bool,
    subpath: Option<String>,
    #[serde(flatten)]
    rest: Rest,
}

#[derive(Deserialize)]
struct Memory {
    size: Option<String>,
    mode: Option<String>,
    #[serde(flatten)]
    rest: Rest,
}

/// The fields of one `--mount` option.
struct Spec(String);

impl Spec {
    fn set(&mut self, key: &str, value: &str) -> Result<()> {
        ensure!(
            !value.contains(',') || !value.contains('"'),
            "a mount value cannot contain both a comma and a quote"
        );
        let quote = if value.contains(',') { "\"" } else { "" };
        self.0 = format!("{},{quote}{key}={value}{quote}", self.0);
        Ok(())
    }
}

impl Bind {
    fn options(&self, spec: &mut Spec) -> Result<()> {
        if let Some(mode) = &self.propagation {
            spec.set("bind-propagation", mode)?;
        }
        if let Some(mode) = &self.recursive {
            spec.set("bind-recursive", mode)?;
        }
        Ok(())
    }
}

impl Volume {
    fn options(&self, spec: &mut Spec) -> Result<()> {
        if self.nocopy {
            spec.set("volume-nocopy", "true")?;
        }
        if let Some(path) = &self.subpath {
            spec.set("volume-subpath", path)?;
        }
        Ok(())
    }
}

impl Memory {
    /// The loader has checked both values.
    fn options(&self, spec: &mut Spec) -> Result<()> {
        // Compose uses zero for no limit of its own.
        if let Some(size) = self.size.as_deref().filter(|size| *size != "0") {
            spec.set("tmpfs-size", size)?;
        }
        if let Some(mode) = &self.mode {
            spec.set("tmpfs-mode", mode)?;
        }
        Ok(())
    }
}

/// Take the labels and driver options of a top-level volume out of `rest`.
pub(super) fn declared(rest: &mut Rest, folder: &Path) -> Result<Declared> {
    let mut take = |key: &str| -> Result<BTreeMap<String, String>> {
        match rest.remove(key) {
            None | Some(Value::Null) => Ok(BTreeMap::new()),
            Some(value) => yaml_serde::from_value(value).with_context(|| format!("invalid {key}")),
        }
    };
    let mut declared = Declared {
        labels: take("labels")?,
        options: take("driver_opts")?,
    };
    // A relative folder belongs to the project, like a bind source.
    let binds = |list: &String| list.split(',').any(|word| matches!(word, "bind" | "rbind"));
    if declared.options.get("o").is_some_and(binds) {
        if let Some(device) = declared.options.get_mut("device") {
            // Without the dot of `./data`.
            let path: PathBuf = folder.join(&*device).components().collect();
            *device = path
                .to_str()
                .context("expected a UTF-8 directory")?
                .to_owned();
        }
    }
    Ok(declared)
}

impl Mount {
    /// `volumes` maps the declared names to the stored ones. Missing folders
    /// that Docker would make are added to `create`.
    pub(super) fn arguments(
        &self,
        volumes: &BTreeMap<&str, String>,
        notes: &Notes,
        create: &mut Vec<PathBuf>,
    ) -> Result<[OsString; 2]> {
        let target = self.target.as_deref().context("a mount needs a target")?;
        let at = format!("volume {target}");
        notes.check(&at, &self.rest, &["consistency"])?;
        let mut spec = Spec(format!("type={}", self.kind));
        spec.set("dst", target)?;
        if self.read_only {
            spec.set("readonly", "true")?;
        }
        match (self.kind.as_str(), &self.source) {
            ("bind", Some(source)) => {
                spec.set("src", source)?;
                if let Some(bind) = &self.bind {
                    notes.check(&at, &bind.rest, &["selinux"])?;
                    bind.options(&mut spec)?;
                    if bind.create_host_path != Some(false) {
                        create.push(source.into());
                    }
                }
            }
            ("volume", source) => {
                if let Some(source) = source {
                    let stored = volumes.get(source.as_str());
                    spec.set("src", stored.context("undeclared named volume")?)?;
                }
                if let Some(volume) = &self.volume {
                    notes.check(&at, &volume.rest, &[])?;
                    volume.options(&mut spec)?;
                }
            }
            ("tmpfs", None) => {
                if let Some(memory) = &self.tmpfs {
                    notes.check(&at, &memory.rest, &[])?;
                    memory.options(&mut spec)?;
                }
            }
            ("bind", None) => bail!("{at}: a bind mount needs a source"),
            ("tmpfs", Some(_)) => bail!("{at}: a tmpfs mount has no source"),
            (kind, _) => bail!("{at}: Bolt does not support {kind} mounts yet"),
        }
        // Options of another type would otherwise be lost.
        let mut unused = Spec(String::new());
        if let Some(bind) = self.bind.as_ref().filter(|_| self.kind != "bind") {
            bind.options(&mut unused)?;
        }
        if let Some(memory) = self.tmpfs.as_ref().filter(|_| self.kind != "tmpfs") {
            memory.options(&mut unused)?;
        }
        // `nocopy` has no meaning for a folder, so Docker ignores it there.
        let subpath = self.volume.as_ref().and_then(|v| v.subpath.as_ref());
        ensure!(
            unused.0.is_empty() && (self.kind == "volume" || subpath.is_none()),
            "{at}: an option does not fit type: {}",
            self.kind
        );
        Ok(["--mount".into(), spec.0.into()])
    }
}
