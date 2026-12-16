//! Options of the cluster that stay in effect for every later start.
use super::{API_PORT, IMAGE};
use crate::cli::args::{Args, Opt};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

const REPOSITORY: &str = "docker.io/rancher/k3s";

#[derive(Debug, PartialEq)]
pub(super) struct Settings {
    pub port: u16,
    pub image: String,
    pub names: Vec<String>,
    pub k3s: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            port: API_PORT,
            image: IMAGE.into(),
            names: Vec::new(),
            k3s: Vec::new(),
        }
    }
}

fn path(store: &Path) -> PathBuf {
    store.join("k8s.json")
}

fn words(value: &Value) -> Option<Vec<String>> {
    let words = value.as_array()?.iter();
    words.map(|word| Some(word.as_str()?.to_owned())).collect()
}

impl Settings {
    pub const OPTIONS: [(&'static str, bool); 6] = [
        ("--port", true),
        ("--version", true),
        ("--image", true),
        ("--tls-san", true),
        ("--k3s-arg", true),
        ("--defaults", false),
    ];

    pub fn options() -> impl Iterator<Item = Opt> {
        Self::OPTIONS.iter().map(|(name, value)| match value {
            true => Opt::value(name, None),
            false => Opt::flag(name, None),
        })
    }

    pub fn load(store: &Path) -> Result<Self> {
        let path = path(store);
        let text = match fs::read(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e).with_context(|| format!("opening {}", path.display())),
        };
        Self::parse(&text)
            .with_context(|| format!("{} is damaged. Remove it to use defaults", path.display()))
    }

    fn parse(text: &[u8]) -> Option<Self> {
        let value: Value = serde_json::from_slice(text).ok()?;
        Some(Self {
            port: value["port"].as_u64()?.try_into().ok()?,
            image: value["image"].as_str()?.to_owned(),
            names: words(&value["names"])?,
            k3s: words(&value["k3s"])?,
        })
    }

    /// Apply the options of one command. A repeated option replaces the list
    /// that was stored before.
    pub fn change(&mut self, args: &Args) -> Result<()> {
        if args.has("--defaults") {
            *self = Self::default();
        }
        if let Some(port) = args.get("--port") {
            let port = port.parse().ok().filter(|port| *port != 0);
            self.port = port.context("--port needs a port number")?;
        }
        match (args.get("--version"), args.get("--image")) {
            (Some(_), Some(_)) => bail!("use either --version or --image"),
            (Some(version), None) => self.image = image(version)?,
            (None, Some(image)) => self.image = image.to_owned(),
            (None, None) => (),
        }
        for (option, list) in [("--tls-san", &mut self.names), ("--k3s-arg", &mut self.k3s)] {
            if args.has(option) {
                *list = args.all(option).map(str::to_owned).collect();
            }
        }
        Ok(())
    }

    pub fn save(&self, store: &Path) -> Result<()> {
        let path = path(store);
        if *self == Self::default() {
            return Self::forget(store);
        }
        let text = json!({
            "port": self.port, "image": self.image, "names": self.names, "k3s": self.k3s,
        });
        let draft = store.join(".k8s.json.new");
        let mut file = File::options()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&draft)?;
        file.write_all(text.to_string().as_bytes())?;
        fs::rename(&draft, &path).context("storing the options of the cluster")
    }

    pub fn forget(store: &Path) -> Result<()> {
        match fs::remove_file(path(store)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }
}

/// The image of a k3s release, such as `v1.37.3+k3s1` or its image tag.
fn image(version: &str) -> Result<String> {
    let tag = version.replace('+', "-");
    let valid = |c: char| c.is_ascii_alphanumeric() || ".-_".contains(c);
    ensure!(
        tag.starts_with('v') && tag.chars().all(valid),
        "--version needs a k3s release such as v1.37.3+k3s1"
    );
    Ok(format!("{REPOSITORY}:{tag}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Args {
        let known: Vec<Opt> = Settings::options().collect();
        let words = words.iter().map(|word| (*word).to_owned()).collect();
        Args::parse(words, "usage", &known).unwrap()
    }

    #[test]
    fn options_stay_until_another_start_changes_them() {
        let store = std::env::temp_dir().join(format!("bolt-k8s-set-{}", std::process::id()));
        fs::create_dir(&store).unwrap();
        let mut settings = Settings::load(&store).unwrap();
        assert_eq!(settings, Settings::default());
        let first = args(&[
            "--port=7443",
            "--version",
            "v1.36.1+k3s1",
            "--tls-san=a.test",
            "--tls-san=b.test",
            "--k3s-arg=--disable=coredns",
        ]);
        settings.change(&first).unwrap();
        settings.save(&store).unwrap();

        let mut settings = Settings::load(&store).unwrap();
        assert_eq!(settings.port, 7443);
        assert_eq!(settings.image, "docker.io/rancher/k3s:v1.36.1-k3s1");
        assert_eq!(settings.names, ["a.test", "b.test"]);
        assert_eq!(settings.k3s, ["--disable=coredns"]);
        settings.change(&args(&["--tls-san=c.test"])).unwrap();
        assert_eq!((settings.port, settings.names.len()), (7443, 1));
        settings.change(&args(&["--defaults"])).unwrap();
        settings.save(&store).unwrap();
        assert!(!path(&store).exists());
        fs::write(path(&store), "{}").unwrap();
        assert!(Settings::load(&store).is_err());
        fs::remove_dir_all(&store).unwrap();
    }

    #[test]
    fn invalid_options_change_nothing() {
        for words in [
            &["--port=0"][..],
            &["--port=x"],
            &["--version=latest"],
            &["--version=v1/../x"],
            &["--version=v1.37.3+k3s1", "--image=demo"],
        ] {
            assert!(
                Settings::default().change(&args(words)).is_err(),
                "{words:?}"
            );
        }
    }
}
