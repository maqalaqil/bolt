//! Access for kubectl. k3s writes a file for its own machine. Bolt gives the
//! entries a name of their own and adds them to the user's configuration.
use anyhow::{ensure, Context, Result};
use std::{
    env,
    fs::{self, DirBuilder, File},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use yaml_serde::{Mapping, Value};

const NAME: &str = "bolt";
/// The lists of a configuration, and what each entry refers to.
const LISTS: [&str; 3] = ["clusters", "contexts", "users"];

/// Rename k3s's generic entries and point them at the published port.
pub(super) fn rewrite(text: &str, port: u16) -> Result<String> {
    let server = "server: https://127.0.0.1:6443";
    ensure!(text.contains(server), "unexpected kubeconfig from k3s");
    let mut out = String::new();
    for line in text.lines() {
        let trimmed = line.trim_start_matches([' ', '-']);
        let start = &line[..line.len() - trimmed.len()];
        let line = match trimmed.split_once(": ") {
            _ if trimmed == server => format!("{start}server: https://127.0.0.1:{port}"),
            Some((key @ ("name" | "cluster" | "user" | "current-context"), "default")) => {
                format!("{start}{key}: {NAME}")
            }
            _ => line.to_owned(),
        };
        out.push_str(&line);
        out.push('\n');
    }
    Ok(out)
}

/// The file that kubectl changes: the first one in KUBECONFIG, or the usual.
fn path() -> Result<PathBuf> {
    let listed = env::var_os("KUBECONFIG").unwrap_or_default();
    let first = env::split_paths(&listed).find(|path| !path.as_os_str().is_empty());
    let home = || Some(PathBuf::from(env::var_os("HOME")?).join(".kube/config"));
    first.or_else(home).context("HOME is not set")
}

fn parse(text: &str) -> Result<Mapping> {
    Ok(match yaml_serde::from_str(text)? {
        Value::Null => Mapping::new(),
        Value::Mapping(entries) => entries,
        _ => anyhow::bail!("not a kubeconfig"),
    })
}

/// Take Bolt's entries out of one list, and leave everybody else's alone.
fn without(config: &mut Mapping, list: &str) -> Result<Vec<Value>> {
    let entries = match config.remove(list) {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Sequence(entries)) => entries,
        Some(_) => anyhow::bail!("{list} is not a list"),
    };
    let ours = |entry: &Value| entry.get("name").and_then(Value::as_str) == Some(NAME);
    Ok(entries.into_iter().filter(|entry| !ours(entry)).collect())
}

/// `select` also makes the cluster kubectl's current one.
fn merge(text: &str, ours: &str, select: bool) -> Result<String> {
    let (mut config, mut ours) = (parse(text)?, parse(ours)?);
    for (key, value) in [("apiVersion", "v1"), ("kind", "Config")] {
        if !config.contains_key(key) {
            config.insert(key.into(), value.into());
        }
    }
    for list in LISTS {
        let mut entries = without(&mut config, list)?;
        if let Some(Value::Sequence(new)) = ours.remove(list) {
            entries.extend(new);
        }
        config.insert(list.into(), Value::Sequence(entries));
    }
    let current = config.get("current-context").and_then(Value::as_str);
    if select || current.unwrap_or_default().is_empty() {
        config.insert("current-context".into(), NAME.into());
    }
    Ok(yaml_serde::to_string(&config)?)
}

/// None if the file has nothing of ours.
fn remove(text: &str) -> Result<Option<String>> {
    let before = parse(text)?;
    let mut config = before.clone();
    for list in LISTS {
        if config.contains_key(list) {
            let entries = without(&mut config, list)?;
            config.insert(list.into(), Value::Sequence(entries));
        }
    }
    if config.get("current-context").and_then(Value::as_str) == Some(NAME) {
        config.insert("current-context".into(), "".into());
    }
    let changed = config != before;
    changed
        .then(|| Ok(yaml_serde::to_string(&config)?))
        .transpose()
}

/// Replace the file in one step. A link stays a link.
fn store(path: &Path, text: &str) -> Result<()> {
    let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let folder = path.parent().context("no folder")?;
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?;
    let draft = folder.join(format!(".bolt-kubeconfig-{}", std::process::id()));
    let mut file = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&draft)?;
    let written = file
        .write_all(text.as_bytes())
        .and_then(|()| fs::rename(&draft, &path));
    if written.is_err() {
        let _ = fs::remove_file(&draft);
    }
    Ok(written?)
}

fn read(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Add the cluster as context `bolt`.
pub(super) fn install(ours: &str, select: bool) -> Result<()> {
    let path = path()?;
    let change = || {
        let text = read(&path)?.unwrap_or_default();
        store(&path, &merge(&text, ours, select)?)
    };
    change().with_context(|| format!("adding the cluster to {}", path.display()))
}

pub(super) fn uninstall() -> Result<()> {
    let path = path()?;
    let change = || match read(&path)?.map(|text| remove(&text)) {
        None => Ok(()),
        Some(text) => text?.map_or(Ok(()), |text| store(&path, &text)),
    };
    change().with_context(|| format!("removing the cluster from {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const K3S: &str = "apiVersion: v1\nclusters:\n- cluster:\n    \
        certificate-authority-data: ZGVmYXVsdA==\n    \
        server: https://127.0.0.1:6443\n  name: default\ncontexts:\n- context:\n    \
        cluster: default\n    user: default\n  name: default\n\
        current-context: default\nusers:\n- name: default\n  user:\n    \
        client-key-data: a2V5\n";
    const WORK: &str = "apiVersion: v1\nkind: Config\nclusters:\n- name: work\n  \
        cluster: {server: 'https://work.test'}\ncontexts:\n- name: work\n  \
        context: {cluster: work, user: me}\ncurrent-context: work\nusers:\n- name: me\n  \
        user: {token: abc}\npreferences: {colors: true}\n";

    #[test]
    fn entries_name_the_cluster_and_its_published_port() {
        let out = rewrite(K3S, 28443).unwrap();
        assert!(out.contains("    server: https://127.0.0.1:28443\n  name: bolt\n"));
        assert!(out.contains("    cluster: bolt\n    user: bolt\n  name: bolt\n"));
        assert!(out.contains("current-context: bolt\nusers:\n- name: bolt\n  user:\n"));
        assert!(out.contains("ZGVmYXVsdA==") && !out.contains("default"));
        assert!(rewrite("apiVersion: v1", 1).is_err());
    }

    #[test]
    fn other_clusters_stay_as_they_are() {
        let ours = rewrite(K3S, 28443).unwrap();
        let both = merge(WORK, &ours, false).unwrap();
        // A second start replaces the entries instead of adding more.
        assert_eq!(merge(&both, &ours, false).unwrap(), both);
        let config = parse(&both).unwrap();
        assert_eq!(config["current-context"], Value::from("work"));
        for list in LISTS {
            assert_eq!(config[list].as_sequence().unwrap().len(), 2, "{list}");
        }
        let chosen = parse(&merge(&both, &ours, true).unwrap()).unwrap();
        assert_eq!(chosen["current-context"], Value::from("bolt"));
        let left = remove(&both).unwrap().unwrap();
        assert_eq!(parse(&left).unwrap(), parse(WORK).unwrap());
        assert_eq!(remove(WORK).unwrap(), None);
        assert!(merge("[]", &ours, false).is_err());
        assert!(merge("clusters: 3", &ours, false).is_err());
    }

    #[test]
    fn a_new_configuration_uses_the_cluster() {
        let ours = rewrite(K3S, 28443).unwrap();
        let config = parse(&merge("", &ours, false).unwrap()).unwrap();
        assert_eq!(config["current-context"], Value::from("bolt"));
        assert_eq!(config["kind"], Value::from("Config"));
    }

    #[test]
    fn a_linked_file_stays_linked_and_private() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = env::temp_dir().join(format!("bolt-kubeconfig-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("real"), "old").unwrap();
        symlink("real", dir.join("config")).unwrap();
        store(&dir.join("config"), "new").unwrap();
        assert!(fs::symlink_metadata(dir.join("config"))
            .unwrap()
            .is_symlink());
        let mode = fs::metadata(dir.join("real")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(fs::read_to_string(dir.join("real")).unwrap(), "new");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        fs::remove_dir_all(&dir).unwrap();
    }
}
