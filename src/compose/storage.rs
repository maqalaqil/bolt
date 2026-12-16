//! Mounts of a Compose service as options of `bolt run`.
use super::plan::{Notes, Rest};
use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use std::{collections::BTreeMap, ffi::OsString, path::PathBuf};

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
    #[serde(flatten)]
    rest: Rest,
}

#[derive(Deserialize)]
struct Bind {
    create_host_path: Option<bool>,
    #[serde(flatten)]
    rest: Rest,
}

#[derive(Deserialize)]
struct Volume {
    #[serde(default)]
    nocopy: bool,
    #[serde(flatten)]
    rest: Rest,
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
        if let Some(bind) = &self.bind {
            notes.check(&at, &bind.rest, &["selinux"])?;
        }
        if let Some(volume) = &self.volume {
            notes.check(&at, &volume.rest, &[])?;
        }
        let nocopy = self.volume.as_ref().is_some_and(|volume| volume.nocopy);
        let source = match (self.kind.as_str(), &self.source) {
            ("bind", Some(source)) => {
                let wanted = self.bind.as_ref().and_then(|bind| bind.create_host_path);
                if self.bind.is_some() && wanted != Some(false) {
                    create.push(source.into());
                }
                source
            }
            ("volume", Some(source)) => volumes
                .get(source.as_str())
                .context("undeclared named volume")?,
            ("volume", None) => {
                ensure!(!target.contains(','), "comma in mount target");
                let mut spec = format!("type=volume,dst={target}");
                for (option, on) in [("readonly", self.read_only), ("volume-nocopy", nocopy)] {
                    if on {
                        spec = format!("{spec},{option}");
                    }
                }
                return Ok(["--mount".into(), spec.into()]);
            }
            (kind, _) => bail!("{at}: Bolt does not support {kind} mounts yet"),
        };
        ensure!(!source.contains(':'), "colon in bind path");
        let mut mode = String::from(if self.read_only { "ro" } else { "rw" });
        if nocopy && self.kind == "volume" {
            mode.push_str(",nocopy");
        }
        Ok(["-v".into(), format!("{source}:{target}:{mode}").into()])
    }
}
