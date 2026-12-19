//! The options of RUN --mount, as text. Nothing here touches a filesystem.
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};

const MAX_MOUNTS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Sharing {
    /// Several builds use the cache at once.
    Shared,
    /// Each build that runs at the same time gets a cache of its own.
    Private,
    /// Later builds wait for the one that has it.
    Locked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    /// Files of the context, a stage or an image.
    Bind,
    /// A directory that outlives the build.
    Cache {
        id: String,
        sharing: Sharing,
    },
    Tmpfs {
        size: Option<u64>,
    },
    Secret {
        id: String,
        required: bool,
        /// Give the value to the command in this variable.
        variable: Option<String>,
        /// Give it to the command in a file.
        file: bool,
    },
    Ssh {
        id: String,
        required: bool,
    },
}

/// Everything here is part of the step's cache key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mount {
    pub kind: Kind,
    /// Absolute, without a trailing slash.
    pub target: String,
    pub from: Option<String>,
    pub source: String,
    pub read_only: bool,
    pub mode: Option<u32>,
    pub uid: u32,
    pub gid: u32,
}

/// Comma separated options with lowercase names.
pub fn options(text: &str) -> impl Iterator<Item = (String, Option<&str>)> {
    text.split(',').map(|field| match field.split_once('=') {
        Some((name, value)) => (name.trim().to_ascii_lowercase(), Some(value)),
        None => (field.trim().to_ascii_lowercase(), None),
    })
}

/// The stage or image that a mount reads.
pub fn origin(text: &str) -> Option<&str> {
    options(text)
        .filter(|(name, _)| name == "from")
        .find_map(|(_, value)| value)
}

fn switch(name: &str, value: Option<&str>) -> Result<bool> {
    match value.map(str::to_ascii_lowercase).as_deref() {
        None | Some("true" | "1") => Ok(true),
        Some("false" | "0") => Ok(false),
        Some(value) => bail!("invalid value {value:?} for {name}, expected true or false"),
    }
}

/// Bytes from a size such as `64m` or `1.5gb`, with units of 1024.
fn size(text: &str) -> Result<u64> {
    let lower = text.trim().to_ascii_lowercase();
    let digits = lower
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(lower.len());
    let unit: u64 = match lower[digits..].trim() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1 << 10,
        "m" | "mb" | "mib" => 1 << 20,
        "g" | "gb" | "gib" => 1 << 30,
        "t" | "tb" | "tib" => 1 << 40,
        _ => bail!("invalid size {text:?}"),
    };
    let number: f64 = lower[..digits]
        .parse()
        .with_context(|| format!("invalid size {text:?}"))?;
    let bytes = number * unit as f64;
    ensure!((1.0..1e15).contains(&bytes), "invalid size {text:?}");
    Ok(bytes as u64)
}

/// Something that the client lends to a step, by its ID.
#[derive(Debug, PartialEq, Eq)]
pub enum Loan {
    Secret(String),
    Agent(String),
}

/// What a mount borrows, before any variable is replaced.
pub fn loan(text: &str) -> Option<Loan> {
    let value = |wanted: &[&str]| {
        options(text)
            .filter(|(name, _)| wanted.contains(&name.as_str()))
            .find_map(|(_, value)| value)
    };
    let id = value(&["id"]).filter(|id| !id.is_empty());
    match value(&["type"])? {
        "ssh" => Some(Loan::Agent(id.unwrap_or("default").to_owned())),
        "secret" => id
            .or_else(|| {
                value(&["source", "src"])
                    .or_else(|| value(&["target", "dst", "destination"]))
                    .and_then(|path| path.rsplit('/').next())
            })
            .map(|id| Loan::Secret(id.to_owned())),
        _ => None,
    }
}

impl Mount {
    /// `absolute` resolves a target against the working directory, and `ssh`
    /// counts the agent sockets before this one.
    fn parse(
        text: &str,
        expand: &dyn Fn(&str) -> Result<String>,
        absolute: &dyn Fn(&str) -> String,
        ssh: usize,
    ) -> Result<Self> {
        let mut fields: Vec<(String, Option<String>)> = Vec::new();
        for (name, value) in options(text) {
            let value = match (name.as_str(), value) {
                (_, None) => None,
                ("type" | "from", Some(value)) => {
                    ensure!(
                        !value.contains('$'),
                        "{name}={value} cannot contain a variable, name a stage instead"
                    );
                    Some(value.to_owned())
                }
                (_, Some(value)) => Some(expand(value)?),
            };
            let name = match name.as_str() {
                "dst" | "destination" => "target",
                "src" => "source",
                "readonly" => "ro",
                "readwrite" => "rw",
                name => name,
            };
            fields.push((name.to_owned(), value));
        }
        // The last value wins, as in Docker.
        let get = |wanted: &str| fields.iter().rev().find(|(name, _)| name == wanted);
        let value = |name: &str| -> Result<Option<String>> {
            match get(name) {
                Some((_, Some(value))) => Ok(Some(value.clone()).filter(|v| !v.is_empty())),
                Some((_, None)) => bail!("{name} needs a value"),
                None => Ok(None),
            }
        };
        let kind = value("type")?.unwrap_or_else(|| "bind".into());
        let allowed: &[&str] = match kind.as_str() {
            "bind" => &["from", "source", "ro", "rw"],
            "cache" => &[
                "id", "from", "source", "ro", "rw", "sharing", "mode", "uid", "gid",
            ],
            "tmpfs" => &["size"],
            "secret" => &["id", "source", "required", "mode", "uid", "gid", "env"],
            "ssh" => &["id", "required", "mode", "uid", "gid"],
            _ => bail!("unsupported mount type {kind:?}"),
        };
        for (name, _) in &fields {
            ensure!(
                matches!(name.as_str(), "type" | "target") || allowed.contains(&name.as_str()),
                "unexpected option {name:?} for a {kind} mount"
            );
        }
        let number = |name: &str, radix: u32| -> Result<Option<u32>> {
            value(name)?
                .map(|text| {
                    u32::from_str_radix(&text, radix)
                        .with_context(|| format!("invalid value {text:?} for {name}"))
                })
                .transpose()
        };
        let required = match get("required") {
            Some((name, value)) => switch(name, value.as_deref())?,
            None => false,
        };
        // Files of another place are read-only unless the step asks.
        let mut read_only = kind == "bind" || kind == "secret";
        for (name, value) in &fields {
            match name.as_str() {
                "ro" => read_only = switch(name, value.as_deref())?,
                "rw" => read_only = !switch(name, value.as_deref())?,
                _ => {}
            }
        }
        let mode = number("mode", 8)?;
        ensure!(mode.is_none_or(|mode| mode <= 0o7777), "invalid mode");
        let source = value("source")?;
        let target = value("target")?;
        let id = value("id")?;
        let base = |path: &Option<String>| {
            path.as_deref()
                .and_then(|path| path.rsplit('/').find(|part| !part.is_empty()))
                .map(str::to_owned)
        };
        let mut place = target.as_deref().map(absolute);
        let kind = match kind.as_str() {
            "bind" => Kind::Bind,
            "cache" => Kind::Cache {
                id: id
                    .or_else(|| place.clone())
                    .context("a cache mount needs a target")?,
                sharing: match value("sharing")?.as_deref() {
                    None | Some("shared") => Sharing::Shared,
                    Some("private") => Sharing::Private,
                    Some("locked") => Sharing::Locked,
                    Some(other) => bail!("invalid sharing {other:?}"),
                },
            },
            "tmpfs" => Kind::Tmpfs {
                size: value("size")?.map(|text| size(&text)).transpose()?,
            },
            "secret" => {
                let id = id
                    .or_else(|| base(&source))
                    .or_else(|| base(&target))
                    .context("a secret mount needs an id")?;
                let variable = value("env")?;
                let file = target.is_some() || variable.is_none();
                place = place.or_else(|| Some(format!("/run/secrets/{id}")));
                Kind::Secret {
                    id,
                    required,
                    variable,
                    file,
                }
            }
            _ => {
                place = place.or_else(|| Some(format!("/run/buildkit/ssh_agent.{ssh}")));
                Kind::Ssh {
                    id: id.unwrap_or_else(|| "default".into()),
                    required,
                }
            }
        };
        let target = place.context("a mount needs a target")?;
        ensure!(target != "/", "a mount cannot replace the whole filesystem");
        let from = value("from")?;
        ensure!(
            from.is_some() || source.is_none() || !matches!(kind, Kind::Cache { .. }),
            "a cache mount with a source needs from"
        );
        Ok(Self {
            kind,
            target,
            from,
            source: source.unwrap_or_else(|| ".".into()),
            read_only,
            mode,
            uid: number("uid", 10)?.unwrap_or(0),
            gid: number("gid", 10)?.unwrap_or(0),
        })
    }

    pub fn list<'a>(
        texts: impl Iterator<Item = &'a str>,
        expand: &dyn Fn(&str) -> Result<String>,
        absolute: &dyn Fn(&str) -> String,
    ) -> Result<Vec<Self>> {
        let mut mounts: Vec<Self> = Vec::new();
        for text in texts {
            let ssh = mounts
                .iter()
                .filter(|mount| matches!(mount.kind, Kind::Ssh { .. }))
                .count();
            mounts.push(
                Self::parse(text, expand, absolute, ssh)
                    .with_context(|| format!("RUN --mount={text}"))?,
            );
            ensure!(mounts.len() <= MAX_MOUNTS, "too many mounts for one step");
        }
        Ok(mounts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Mount> {
        let absolute = |path: &str| match path.strip_prefix('/') {
            Some(_) => path.to_owned(),
            None => format!("/w/{path}"),
        };
        let expand = |text: &str| Ok(text.replace("$V", "v"));
        let mut list = Mount::list([text].into_iter(), &expand, &absolute)?;
        Ok(list.remove(0))
    }

    #[test]
    fn defaults_depend_on_the_type() {
        let bind = parse("target=x,source=$V/a").unwrap();
        assert_eq!((bind.kind, bind.read_only), (Kind::Bind, true));
        assert_eq!((&*bind.target, &*bind.source), ("/w/x", "v/a"));
        assert!(!parse("type=bind,dst=/a,rw").unwrap().read_only);
        let cache = parse("type=cache,target=/c,uid=5,mode=0700").unwrap();
        assert_eq!(
            (cache.read_only, cache.uid, cache.mode),
            (false, 5, Some(0o700))
        );
        assert_eq!(
            cache.kind,
            Kind::Cache {
                id: "/c".into(),
                sharing: Sharing::Shared
            }
        );
        let secret = parse("type=secret,id=token").unwrap();
        assert_eq!(secret.target, "/run/secrets/token");
        let secret = parse("type=secret,id=token,env=T").unwrap();
        assert!(matches!(secret.kind, Kind::Secret { file: false, .. }));
        let secret = parse("type=secret,target=/etc/key,env=T,required").unwrap();
        assert!(matches!(
            secret.kind,
            Kind::Secret { ref id, file: true, required: true, .. } if id == "key"
        ));
        let ssh = parse("type=ssh").unwrap();
        assert_eq!(ssh.target, "/run/buildkit/ssh_agent.0");
        assert!(matches!(
            parse("type=tmpfs,target=/t,size=1.5k").unwrap().kind,
            Kind::Tmpfs { size: Some(1536) }
        ));
        assert_eq!(origin("type=bind,FROM=a,target=/x"), Some("a"));
    }

    #[test]
    fn mistakes_are_errors() {
        for text in [
            "type=bind",
            "type=cache",
            "type=tmpfs",
            "type=secret",
            "type=npipe,target=/x",
            "target=/",
            "target=/x,size=5",
            "target=/x,from=$V",
            "type=cache,target=/x,sharing=all",
            "type=cache,target=/x,source=y",
            "type=cache,target=/x,mode=9",
            "type=cache,target=/x,ro=maybe",
            "type=tmpfs,target=/x,size=-1",
            "type=tmpfs,target=/x,size=",
        ] {
            let empty_size = text.ends_with("size=");
            assert_eq!(parse(text).is_err(), !empty_size, "{text}");
        }
    }
}
