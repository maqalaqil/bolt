//! The CRI image service on Bolt's image store.
use super::proto::{Auth, Image};
use crate::{
    image::{self, layers::Layer, name::Remote, store::Platform},
    registry::{self, pull::Progress, Credentials},
};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    os::unix::fs::MetadataExt,
    path::Path,
    sync::Mutex,
};

/// Disk use of each layer. Layers never change once stored.
#[derive(Default)]
pub(super) struct Sizes(Mutex<HashMap<String, u64>>);

impl Sizes {
    fn of(&self, base: &Path, layer: &Layer) -> u64 {
        if let Some(size) = self.0.lock().unwrap().get(layer.key()) {
            return *size;
        }
        let size = usage(&layer.path(base)).0;
        self.0.lock().unwrap().insert(layer.key().to_owned(), size);
        size
    }
}

/// Bytes and inodes under a directory, without following links.
pub(super) fn usage(path: &Path) -> (u64, u64) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return (0, 0);
    };
    let mut total = (meta.blocks() * 512, 1);
    if meta.is_dir() {
        for entry in fs::read_dir(path).into_iter().flatten().flatten() {
            let (bytes, inodes) = usage(&entry.path());
            total = (total.0 + bytes, total.1 + inodes);
        }
    }
    total
}

/// The full name that Kubernetes uses, such as docker.io/library/nginx:1.29.
fn full_name(local: &str) -> String {
    match Remote::parse(local) {
        Ok(remote) => match &remote.digest {
            Some(digest) => format!("{}/{}@{digest}", remote.registry, remote.path),
            None => format!("{}/{}:{}", remote.registry, remote.path, remote.reference()),
        },
        Err(_) => local.to_owned(),
    }
}

/// The user of an image: a number becomes the UID, a name stays a name.
fn user(config: &Value) -> (Option<i64>, String) {
    let user = config["User"].as_str().unwrap_or_default();
    let name = user.split(':').next().unwrap_or_default();
    match name.parse::<i64>() {
        Ok(uid) => (Some(uid), String::new()),
        Err(_) if name.is_empty() => (Some(0), String::new()),
        Err(_) => (None, name.to_owned()),
    }
}

/// Every image of the store, one entry per image ID.
pub(super) fn list(base: &Path, sizes: &Sizes) -> Result<Vec<Image>> {
    let mut by_id: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, id) in image::list(base)? {
        by_id.entry(id).or_default().push(name);
    }
    let mut images = Vec::with_capacity(by_id.len());
    for names in by_id.into_values() {
        match describe(base, &names, sizes) {
            Ok(image) => images.push(image),
            // A broken entry must not hide the others from the kubelet.
            Err(e) => eprintln!("bolt node: skipping image {}: {e:#}", names[0]),
        }
    }
    Ok(images)
}

fn describe(base: &Path, names: &[String], sizes: &Sizes) -> Result<Image> {
    let resolved = image::resolve(base, &names[0])?;
    let details = resolved.inspect(&names[0])?;
    let (uid, user) = user(&details["Config"]);
    let size = resolved
        .layers()?
        .iter()
        .map(|layer| sizes.of(base, layer))
        .sum();
    let digests = details["RepoDigests"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(full_name)
        .collect();
    Ok(Image {
        id: format!("sha256:{}", resolved.id()),
        tags: names.iter().map(|name| full_name(name)).collect(),
        digests,
        size,
        uid,
        user,
    })
}

/// An image by name, digest, `sha256:ID` or ID. None if the store lacks it.
pub(super) fn find(base: &Path, reference: &str, sizes: &Sizes) -> Result<Option<Image>> {
    let id = reference.strip_prefix("sha256:").unwrap_or(reference);
    if image::valid_digest(id) {
        return Ok(list(base, sizes)?
            .into_iter()
            .find(|image| image.id == format!("sha256:{id}")));
    }
    let Ok(remote) = Remote::parse(reference) else {
        return Ok(None);
    };
    let local = remote.local();
    match image::resolve(base, &local) {
        Ok(_) => describe(base, &[local], sizes).map(Some),
        Err(_) => Ok(None),
    }
}

/// Bolt's credentials from the kubelet's AuthConfig, as Docker reads them.
fn credentials(auth: &Auth) -> Result<Option<Credentials>> {
    Credentials::from_json(&json!({
        "username": auth.user, "password": auth.password, "auth": auth.auth,
        "identitytoken": auth.identity_token, "registrytoken": auth.registry_token,
    }))
}

struct Quiet;

impl Progress for Quiet {
    fn message(&self, _text: &str) {}
    fn layer(&self, _id: &str, _state: &str) {}
    fn bytes(&self, _id: &str, _state: &str, _done: u64, _total: u64) {}
}

/// Pull for the kubelet. Returns the image ID, which the kubelet then uses.
pub(super) fn pull(base: &Path, reference: &str, auth: &Auth) -> Result<String> {
    let mut remote = Remote::parse(reference).context("invalid image reference")?;
    if remote.tag.is_none() && remote.digest.is_none() {
        remote.tag = Some("latest".into());
    }
    let credentials = credentials(auth)?;
    let pulled = registry::pull_remote(base, &remote, Platform::native(), credentials, &Quiet)?;
    Ok(format!("sha256:{}", pulled.image.id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_full_and_users_are_split() {
        assert_eq!(full_name("nginx:1.29"), "docker.io/library/nginx:1.29");
        assert_eq!(full_name("registry.test/a/b:2"), "registry.test/a/b:2");
        assert_eq!(
            user(&json!({"User": "1000:1000"})),
            (Some(1000), String::new())
        );
        assert_eq!(user(&json!({})), (Some(0), String::new()));
        assert_eq!(user(&json!({"User": "nginx"})), (None, "nginx".to_owned()));
    }

    #[test]
    fn credentials_follow_docker() {
        let auth = Auth {
            user: "me".into(),
            password: "secret".into(),
            ..Auth::default()
        };
        assert!(matches!(
            credentials(&auth).unwrap(),
            Some(Credentials::Password { user, .. }) if user == "me"
        ));
        assert!(credentials(&Auth::default()).unwrap().is_none());
    }

    #[test]
    fn an_empty_store_has_no_images() {
        let base = std::env::temp_dir().join(format!("bolt-cri-images-{}", std::process::id()));
        fs::create_dir_all(&base).unwrap();
        let sizes = Sizes::default();
        assert!(list(&base, &sizes).unwrap().is_empty());
        assert!(find(&base, "nginx:1.29", &sizes).unwrap().is_none());
        assert!(find(&base, &format!("sha256:{}", "a".repeat(64)), &sizes)
            .unwrap()
            .is_none());
        fs::remove_dir_all(&base).unwrap();
    }
}
