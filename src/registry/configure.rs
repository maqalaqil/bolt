//! `bolt registry` and `bolt proxy` edit the settings file that every pull
//! and push reads. Unknown keys in it are an error, so nothing gets lost.
use super::{
    auth,
    settings::{self, File, Proxies, Settings},
};
use anyhow::{bail, ensure, Context, Result};
use std::{ffi::OsString, fs, os::fd::AsRawFd, path::PathBuf};

const REGISTRY: &str =
    "usage: bolt registry ls | add insecure|mirror|certificate VALUE | rm insecure|mirror|certificate VALUE";
const PROXY: &str = "usage: bolt proxy status | set [--http URL] [--https URL] [--no-proxy LIST] [URL] | import | system | off";

/// Change the settings while no other command does. The result must be valid
/// before it replaces the file.
fn edit(change: impl FnOnce(File) -> Result<File>) -> Result<PathBuf> {
    let directory = settings::directory().context("HOME is not set")?;
    fs::create_dir_all(&directory)?;
    let lock = fs::File::open(&directory)?;
    // SAFETY: flock only uses this live descriptor.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } < 0 {
        return Err(std::io::Error::last_os_error()).context("locking the settings");
    }
    let file = change(settings::read_file(&directory)?)?;
    Settings::from_file(&file)?;
    let path = directory.join("daemon.json");
    let mut text = serde_json::to_vec_pretty(&file)?;
    text.push(b'\n');
    auth::write_private(&path, &text)?;
    Ok(path)
}

/// The list with or without one value. Equal entries are kept once.
fn changed(list: Vec<String>, value: &str, add: bool) -> Result<Vec<String>> {
    let present = list.iter().any(|entry| entry == value);
    ensure!(add || present, "{value} is not in the settings");
    let others = list.into_iter().filter(|entry| entry != value);
    Ok(others.chain(add.then(|| value.to_owned())).collect())
}

fn change(file: File, kind: &str, value: &str, add: bool) -> Result<File> {
    Ok(match kind {
        "insecure" => File {
            insecure_registries: changed(file.insecure_registries, value, add)?,
            ..file
        },
        "mirror" => File {
            registry_mirrors: changed(file.registry_mirrors, value, add)?,
            ..file
        },
        "certificate" => {
            let texts = |paths: Vec<PathBuf>| -> Result<Vec<String>> {
                let text = |path: PathBuf| path.into_os_string().into_string().ok();
                let all = paths.into_iter().map(text).collect::<Option<_>>();
                all.context("a certificate path is not UTF-8")
            };
            let list = changed(texts(file.certificates)?, value, add)?;
            File {
                certificates: list.into_iter().map(PathBuf::from).collect(),
                ..file
            }
        }
        _ => bail!("{REGISTRY}"),
    })
}

/// A certificate is stored by its full path, and only if it holds one.
fn certificate(value: &str, add: bool) -> Result<String> {
    if !add {
        return Ok(value.to_owned());
    }
    let path = fs::canonicalize(value).with_context(|| format!("reading {value}"))?;
    super::tls::check(&path)?;
    path.into_os_string()
        .into_string()
        .ok()
        .context("a certificate path must be UTF-8")
}

fn list(file: &File) -> String {
    let certificates: Vec<_> = file
        .certificates
        .iter()
        .map(|path| path.display().to_string())
        .collect();
    [
        ("insecure", &file.insecure_registries),
        ("mirror", &file.registry_mirrors),
        ("certificate", &certificates),
    ]
    .iter()
    .flat_map(|(kind, values)| values.iter().map(move |v| format!("{kind:<12} {v}\n")))
    .collect()
}

fn current() -> Result<File> {
    settings::read_file(&settings::directory().context("HOME is not set")?)
}

fn words<'a>(args: &'a [OsString], usage: &'static str) -> Result<Vec<&'a str>> {
    args.iter().map(|arg| arg.to_str().context(usage)).collect()
}

pub(crate) fn registry(args: &[OsString]) -> Result<i32> {
    let args = words(args, REGISTRY)?;
    match args.as_slice() {
        [] | ["ls"] => print!("{}", list(&current()?)),
        [action @ ("add" | "rm"), kind, value] => {
            let add = *action == "add";
            let value = match *kind {
                "certificate" => certificate(value, add)?,
                _ => (*value).to_owned(),
            };
            edit(|file| change(file, kind, &value, add))?;
        }
        _ => bail!("{REGISTRY}"),
    }
    Ok(0)
}

/// An address without the password in it.
fn masked(address: &str) -> String {
    let (scheme, rest) = address.split_once("://").unwrap_or(("http", address));
    match rest.rsplit_once('@') {
        Some((user, host)) => {
            let user = user.split(':').next().unwrap_or_default();
            format!("{scheme}://{user}:***@{host}")
        }
        None => address.to_owned(),
    }
}

fn status(proxies: &Proxies, source: &str) -> String {
    let values = [
        ("http", proxies.http_proxy.as_deref().map(masked)),
        ("https", proxies.https_proxy.as_deref().map(masked)),
        ("no-proxy", proxies.no_proxy.clone()),
    ];
    let lines: String = values
        .into_iter()
        .filter_map(|(name, value)| Some((name, value.filter(|v| !v.is_empty())?)))
        .map(|(name, value)| format!("{name:<9} {value}\n"))
        .collect();
    if lines.is_empty() {
        format!("no proxy ({source})\n")
    } else {
        format!("{lines}source    {source}\n")
    }
}

/// `set` replaces only what it names.
fn assigned(old: Proxies, args: &[&str]) -> Result<Proxies> {
    ensure!(!args.is_empty(), "{PROXY}");
    let mut words = args.iter().copied();
    let mut new = old;
    while let Some(word) = words.next() {
        let (name, inline) = match word.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value)),
            _ => (word, None),
        };
        let mut value = || inline.or_else(|| words.next()).context(PROXY);
        new = match name {
            "--http" => Proxies {
                http_proxy: Some(value()?.to_owned()),
                ..new
            },
            "--https" => Proxies {
                https_proxy: Some(value()?.to_owned()),
                ..new
            },
            "--no-proxy" => Proxies {
                no_proxy: Some(value()?.to_owned()),
                ..new
            },
            _ if word.starts_with('-') => bail!("{PROXY}"),
            _ => Proxies {
                http_proxy: Some(word.to_owned()),
                https_proxy: Some(word.to_owned()),
                ..new
            },
        };
    }
    Ok(new)
}

/// The proxy that Docker's client passes to containers and builds.
fn from_docker(config: &serde_json::Value) -> Result<Proxies> {
    let default = &config["proxies"]["default"];
    let text = |key: &str| default[key].as_str().map(str::to_owned);
    let found = Proxies {
        http_proxy: text("httpProxy"),
        https_proxy: text("httpsProxy"),
        no_proxy: text("noProxy"),
    };
    ensure!(
        found.http_proxy.is_some() || found.https_proxy.is_some(),
        "Docker's configuration names no proxy under proxies.default"
    );
    Ok(found)
}

pub(crate) fn proxy(args: &[OsString]) -> Result<i32> {
    let args = words(args, PROXY)?;
    let proxies = match args.as_slice() {
        [] | ["status"] => {
            let file = current()?;
            let (proxies, source) = match file.proxies {
                Some(proxies) => (proxies, "daemon.json"),
                None => (settings::environment(), "environment"),
            };
            print!("{}", status(&proxies, source));
            return Ok(0);
        }
        ["set", rest @ ..] => {
            edit(|file| {
                let old = file.proxies.clone().unwrap_or_default();
                Ok(File {
                    proxies: Some(assigned(old, rest)?),
                    ..file
                })
            })?;
            return Ok(0);
        }
        ["import"] => Some(from_docker(&auth::read_config()?)?),
        ["system"] => None,
        ["off"] => Some(Proxies::default()),
        _ => bail!("{PROXY}"),
    };
    edit(|file| Ok(File { proxies, ..file }))?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_are_added_once_and_removed_by_value() -> Result<()> {
        let file = change(File::default(), "insecure", "a.lan:5000", true)?;
        let file = change(file, "insecure", "a.lan:5000", true)?;
        let file = change(file, "mirror", "https://m.lan", true)?;
        assert_eq!(file.insecure_registries, ["a.lan:5000"]);
        assert_eq!(
            list(&file),
            "insecure     a.lan:5000\nmirror       https://m.lan\n"
        );
        let file = change(file, "insecure", "a.lan:5000", false)?;
        assert!(file.insecure_registries.is_empty());
        assert!(change(file.clone(), "insecure", "a.lan:5000", false).is_err());
        assert!(change(file, "other", "a", true).is_err());
        Ok(())
    }

    #[test]
    fn proxies_change_only_where_named_and_hide_passwords() -> Result<()> {
        let both = assigned(Proxies::default(), &["http://u:secret@p.lan:3128"])?;
        let one = assigned(both, &["--https=http://q.lan", "--no-proxy", "a,b"])?;
        assert_eq!(
            status(&one, "daemon.json"),
            "http      http://u:***@p.lan:3128\nhttps     http://q.lan\nno-proxy  a,b\nsource    daemon.json\n"
        );
        assert_eq!(status(&Proxies::default(), "x"), "no proxy (x)\n");
        for bad in [&[][..], &["--http"], &["--other", "x"]] {
            assert!(assigned(Proxies::default(), bad).is_err(), "{bad:?}");
        }
        Ok(())
    }

    #[test]
    fn docker_settings_are_imported() -> Result<()> {
        let config = serde_json::json!({"proxies": {"default": {
            "httpsProxy": "http://p.lan:3128", "noProxy": "corp.lan"
        }}});
        let found = from_docker(&config)?;
        assert_eq!(found.https_proxy.as_deref(), Some("http://p.lan:3128"));
        assert_eq!(found.no_proxy.as_deref(), Some("corp.lan"));
        assert!(from_docker(&serde_json::json!({})).is_err());
        Ok(())
    }
}
