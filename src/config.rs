//! Normalized execution settings from a single Linux image. These are data,
//! never CLI flags, shell fragments for the host or host environment lookups.
use crate::runtime::Job;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, ffi::OsString, path::Path};

mod metadata;
pub use metadata::{Metadata, MAX_BYTES as MAX_METADATA};

// Bound the cost of parsing and retaining a tag, even in the daemon. Encoded
// JSON size also accounts for escaping, environment values and empty arguments.
pub const MAX_CONFIG: usize = 128 * 1024;

/// An empty selection inherits the image identity. An explicit root choice
/// must stay distinguishable from that default until image resolution. Names
/// are looked up later, in the account files of the running container.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct User(String);

impl User {
    pub fn parse(value: &str) -> Result<Self> {
        let (user, group) = value.split_once(':').unwrap_or((value, "0"));
        for part in [user, group] {
            ensure!(
                part.len() <= 256
                    && !part.starts_with(['-', '+'])
                    && !part.contains([':', '/', '\0', '\n'])
                    && !(part.is_empty() && !value.is_empty()),
                "expected USER[:GROUP] as names or numeric IDs"
            );
            ensure!(
                !part.bytes().all(|b| b.is_ascii_digit())
                    || part.is_empty()
                    || part
                        .parse()
                        .is_ok_and(|id: u32| id <= crate::runtime::identity::IDS),
                "container user and group IDs must be at most {}",
                crate::runtime::identity::IDS
            );
        }
        Ok(Self(value.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub(crate) fn parts(&self) -> (&str, Option<&str>) {
        match self.0.split_once(':') {
            Some((user, group)) => (user, Some(group)),
            None => (&self.0, None),
        }
    }

    /// Root needs no delegated IDs, under any of its usual spellings.
    pub fn is_root(&self) -> bool {
        let (user, group) = self.parts();
        matches!(user, "" | "0" | "root") && matches!(group, None | Some("0" | "root"))
    }
}

/// Validate one supplementary group name or ID.
pub(crate) fn group(value: &str) -> Result<String> {
    ensure!(
        !value.is_empty() && !value.contains(':'),
        "expected a group name or ID"
    );
    User::parse(&format!("0:{value}"))?;
    Ok(value.to_owned())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct Defaults {
    entrypoint: Vec<String>,
    cmd: Vec<String>,
    env: Vec<String>,
    working_dir: Box<str>,
    user: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    metadata: Option<Box<Metadata>>,
}

impl Defaults {
    pub fn from_oci(value: &Value) -> Result<Self> {
        ensure!(value.is_null() || value.is_object(), "invalid image config");
        // The archive contains many optional fields. Accept only the known
        // execution fields, and reject malformed types instead of coercing.
        let strings = |key: &str| -> Result<Vec<String>> {
            if value[key].is_null() {
                return Ok(Vec::new());
            }
            let values = value[key]
                .as_array()
                .with_context(|| format!("invalid image {key}"))?;
            ensure!(values.len() <= 4096, "too many entries in image {key}");
            values
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(str::to_owned)
                        .with_context(|| format!("non-string in image {key}"))
                })
                .collect()
        };
        let string = |key: &str| -> Result<String> {
            if value[key].is_null() {
                return Ok(String::new());
            }
            value[key]
                .as_str()
                .map(str::to_owned)
                .with_context(|| format!("invalid image {key}"))
        };
        let mut settings = Self {
            entrypoint: strings("Entrypoint")?,
            cmd: strings("Cmd")?,
            env: strings("Env")?,
            working_dir: string("WorkingDir")?.into(),
            user: string("User")?,
            metadata: Metadata::from_oci(value)?,
        };
        // Docker represents an explicitly reset entrypoint as [""].
        if settings.entrypoint == [""] {
            settings.entrypoint.clear();
        }
        settings.validate()?;
        Ok(settings)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.entrypoint.len() <= 4096 && self.cmd.len() <= 4096 && self.env.len() <= 4096,
            "too many image arguments or variables"
        );
        ensure!(
            self.working_dir.is_empty() || Path::new(&*self.working_dir).is_absolute(),
            "image WorkingDir must be absolute"
        );
        ensure!(
            self.entrypoint
                .iter()
                .chain(&self.cmd)
                .chain(&self.env)
                .map(String::as_str)
                .chain([&*self.working_dir, self.user.as_str()])
                .all(|x| !x.contains('\0')),
            "NUL in image settings"
        );
        ensure!(
            self.entrypoint
                .first()
                .or(self.cmd.first())
                .is_none_or(|s| !s.is_empty()),
            "empty image executable"
        );
        for pair in &self.env {
            ensure!(
                pair.split_once('=').is_some_and(|(key, _)| !key.is_empty()),
                "expected NAME=VALUE in image Env"
            );
        }
        let metadata = self.metadata.as_ref().map_or(Ok(0), |m| m.validate())?;
        ensure!(
            serde_json::to_vec(self)?.len() <= MAX_CONFIG + metadata,
            "image settings exceed 128 KiB"
        );
        Ok(())
    }

    pub(crate) fn metadata(&self) -> Option<&Metadata> {
        self.metadata.as_deref()
    }

    /// The `Config` object of `docker image inspect`.
    pub(crate) fn describe(&self) -> Result<Value> {
        let plain = Self {
            metadata: None,
            ..self.clone()
        };
        let mut config = serde_json::to_value(plain)?;
        if let Some(metadata) = &self.metadata {
            metadata.describe(&mut config);
        }
        Ok(config)
    }

    pub(crate) fn user(&self) -> &str {
        &self.user
    }

    pub(crate) fn has_default_command(&self) -> bool {
        !self.entrypoint.is_empty() || !self.cmd.is_empty()
    }

    pub(crate) fn check_user(&self) -> Result<User> {
        User::parse(&self.user).context("unsupported image USER")
    }
}

/// Called once in the parent, before any worker starts. The same resolution
/// path is used for CLI runs, parallel workers, Compose and API containers.
pub fn apply(config: Option<&Defaults>, job: &mut Job, allow_shell: bool) -> Result<()> {
    let overridden = job.entrypoint.is_some();
    if let Some(config) = config {
        if job.user.as_str().is_empty() {
            job.user = config.check_user()?;
        }
        if !overridden && !config.entrypoint.is_empty() {
            job.entrypoint = Some(config.entrypoint.iter().map(OsString::from).collect());
        }
        if job.args.is_empty() && !job.clear_cmd {
            job.args = config.cmd.iter().map(OsString::from).collect();
        }
        if job.cwd.is_empty() && !config.working_dir.is_empty() {
            job.cwd = OsString::from(&*config.working_dir);
        }
        if !config.env.is_empty() {
            let mut env = BTreeMap::<OsString, OsString>::new();
            for pair in &config.env {
                let (k, v) = pair.split_once('=').context("invalid image environment")?;
                env.insert(k.into(), v.into());
            }
            env.extend(std::mem::take(&mut job.env));
            job.env = env.into_iter().collect();
        }
    } else if allow_shell && job.args.is_empty() && !overridden && !job.clear_cmd {
        // Backward compatibility for a raw rootfs import with no manifest.
        job.args.push("/bin/sh".into());
    }
    if job.cwd.is_empty() {
        job.cwd = "/".into();
    }
    if let Some(prefix) = &job.entrypoint {
        job.args.splice(0..0, prefix.iter().cloned());
    }
    ensure!(
        job.args.first().is_some_and(|s| !s.is_empty()),
        "no executable. Supply a command or an image with CMD or ENTRYPOINT"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn prepare(value: Value, args: &[&str]) -> Result<Job> {
        let config = Defaults::from_oci(&value)?;
        let (_, mut job) = crate::job_from(args.iter().map(OsString::from).collect())?;
        apply(Some(&config), &mut job, false)?;
        Ok(job)
    }

    #[test]
    fn overrides_preserve_arguments_without_host_expansion() -> Result<()> {
        let base = json!({"Entrypoint":["tool","--verbose"],"Cmd":["$HOME","a b",""],"WorkingDir":"/app","User":"0:0",
            "Env":["A=ignored","A=second","B=x=y","C=$HOME"]});
        let job = prepare(base.clone(), &["demo"])?;
        assert_eq!(job.args, ["tool", "--verbose", "$HOME", "a b", ""]);
        assert_eq!(job.cwd, "/app");
        let job = prepare(base.clone(), &["-w", "/", "-e", "A=", "demo", "--help"])?;
        assert_eq!(job.args, ["tool", "--verbose", "--help"]);
        assert_eq!(job.cwd, "/");
        assert_eq!(
            job.env,
            vec![
                ("A".into(), "".into()),
                ("B".into(), "x=y".into()),
                ("C".into(), "$HOME".into())
            ]
        );
        assert_eq!(
            prepare(base.clone(), &["--entrypoint=/bin/true", "demo"])?.args,
            ["/bin/true"]
        );
        assert_eq!(
            prepare(base.clone(), &["--entrypoint", "", "demo", "/bin/ls"])?.args,
            ["/bin/ls"]
        );
        assert!(prepare(base, &["--entrypoint=", "demo"]).is_err());
        Ok(())
    }

    #[test]
    fn numeric_image_identity_is_inherited_or_explicitly_overridden() -> Result<()> {
        let image = json!({"Cmd":["true"], "User":"1001:2002"});
        let inherited = prepare(image.clone(), &["demo", "id"])?;
        assert!(!inherited.user.is_root());
        assert_eq!(inherited.user.parts(), ("1001", Some("2002")));
        let explicit = prepare(image.clone(), &["-u", "nobody:65536", "demo"])?;
        assert_eq!(explicit.user.parts(), ("nobody", Some("65536")));
        assert!(prepare(image, &["--user", "root", "demo"])?.user.is_root());
        let named = prepare(
            json!({"User":"postgres", "Cmd":["true"]}),
            &["--entrypoint", "/bin/id", "demo"],
        )?;
        assert_eq!(named.user.as_str(), "postgres");
        Ok(())
    }

    #[test]
    fn malformed_metadata_and_unmapped_users_fail_closed() {
        for bad in [
            json!({"Cmd":"echo hello"}),
            json!({"Entrypoint":[1]}),
            json!({"Cmd":[""]}),
            json!({"WorkingDir":"relative"}),
            json!({"Env":["X"]}),
            json!({"Env":["=abc"]}),
            json!({"User":1000}),
            json!({"Entrypoint":["a\0b"]}),
            json!({"Env":["K=\0"]}),
            json!({"Cmd":["x".repeat(MAX_CONFIG)]}),
            json!({"Cmd":vec!["";4097]}),
        ] {
            assert!(Defaults::from_oci(&bad).is_err());
        }
        for user in [
            "-1", "1:", ":1", "a/b", "65537:1", "1:65537", "1:1:1", "+1:5",
        ] {
            assert!(prepare(json!({"User":user,"Cmd":["true"]}), &["demo"]).is_err());
        }
        assert!(prepare(json!({"Cmd":null,"Entrypoint":[]}), &["demo"]).is_err());
        assert!(prepare(json!({"Cmd":["true"],"Entrypoint":[""]}), &["demo"]).is_ok());
    }
}
