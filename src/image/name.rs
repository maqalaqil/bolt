//! Local image names. A name is either a short native tag such as `demo` or
//! `app:v1`, or a full reference: `registry:port/namespace/name:tag@digest`.
//! Docker Hub's spellings of one image share one store entry.
use anyhow::{ensure, Context, Result};
use std::{
    borrow::Cow,
    path::{Path, PathBuf},
};

// A name is one file name in the store. Linux limits those to 255 bytes.
const MAX: usize = 255;
// Never valid in a name, so a full name maps to exactly one file.
const SLASH: char = '+';

fn short(name: &str) -> bool {
    name.len() <= 128
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
}

/// A lowercase repository component with single separators inside it.
pub(crate) fn component(part: &str) -> bool {
    part.as_bytes()
        .first()
        .zip(part.as_bytes().last())
        .is_some_and(|(a, b)| a.is_ascii_alphanumeric() && b.is_ascii_alphanumeric())
        && part
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"._-".contains(&c))
        && part
            .split(|c: char| c.is_ascii_alphanumeric())
            .all(|sep| matches!(sep, "" | "." | "_" | "__") || sep.bytes().all(|c| c == b'-'))
}

pub(crate) fn valid_label(tag: &str) -> bool {
    (1..=128).contains(&tag.len())
        && !tag.starts_with(['.', '-'])
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

/// Docker reads the first component as a registry only if it looks like one.
fn is_registry(part: &str) -> bool {
    part == "localhost" || part.contains(['.', ':']) || part.bytes().any(|b| b.is_ascii_uppercase())
}

fn registry(part: &str) -> bool {
    let (host, port) = match part.strip_prefix('[').and_then(|s| s.split_once(']')) {
        Some((address, rest)) => {
            if address.parse::<std::net::Ipv6Addr>().is_err() {
                return false;
            }
            match rest.strip_prefix(':') {
                Some(port) => ("ip", Some(port)),
                None if rest.is_empty() => ("ip", None),
                None => return false,
            }
        }
        None => match part.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (part, None),
        },
    };
    port.is_none_or(|p| p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok())
        && host.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn split_tag(name: &str) -> (&str, Option<&str>) {
    match name.rsplit_once(':') {
        Some((repository, tag)) if !tag.contains('/') => (repository, Some(tag)),
        _ => (name, None),
    }
}

/// A name without its tag or digest.
pub(crate) fn repository(name: &str) -> &str {
    split_tag(name.split_once('@').map_or(name, |(tagged, _)| tagged)).0
}

/// A repository with no tag or digest, in any of its spellings.
pub(crate) fn is_repository(name: &str) -> bool {
    full(name) && repository(name) == name
}

/// Drop Docker Hub's implied registry and namespace.
fn familiar(name: &str) -> &str {
    let path = ["docker.io/", "index.docker.io/"]
        .iter()
        .find_map(|prefix| name.strip_prefix(prefix))
        .unwrap_or(name);
    match path.strip_prefix("library/") {
        Some(official) if !official.contains('/') => official,
        _ => path,
    }
}

fn full(name: &str) -> bool {
    let (tagged, digest) = match name.split_once('@') {
        Some((tagged, digest)) => (tagged, Some(digest)),
        None => (name, None),
    };
    let (repository, tag) = split_tag(tagged);
    let path = match repository.split_once('/') {
        Some((first, path)) if is_registry(first) => {
            if !registry(first) {
                return false;
            }
            path
        }
        _ => repository,
    };
    tag.is_none_or(valid_label)
        && digest.is_none_or(|d| d.strip_prefix("sha256:").is_some_and(super::valid_digest))
        && path.split('/').all(component)
}

/// The one spelling that the store uses for a name. As in Docker, a digest
/// takes the place of a tag given next to it.
pub(crate) fn canonical(name: &str) -> Result<Cow<'_, str>> {
    if short(name) {
        return Ok(Cow::Borrowed(name));
    }
    ensure!(
        name.len() <= 2 * MAX && full(name),
        "invalid image name {name:?}: expected NAME[:TAG] or REGISTRY/PATH[:TAG][@sha256:DIGEST]"
    );
    let name = familiar(name);
    let stored = match name.split_once('@') {
        Some((tagged, digest)) => {
            let (repository, _) = split_tag(tagged);
            Cow::Owned(format!("{repository}@{}", digest.to_ascii_lowercase()))
        }
        None => Cow::Borrowed(name),
    };
    ensure!(
        stored.len() <= MAX,
        "image name is too long ({MAX} bytes at most)"
    );
    Ok(stored)
}

pub(crate) fn validate(name: &str) -> Result<()> {
    canonical(name).map(drop)
}

/// A name that an import, build or tag may create. Only content defines what
/// a digest refers to.
pub(crate) fn validate_new(name: &str) -> Result<()> {
    validate(name)?;
    ensure!(
        !name.contains('@'),
        "cannot assign a digest, use NAME[:TAG] for {name:?}"
    );
    Ok(())
}

/// Where a store directory keeps the entry for this name.
pub(crate) fn entry(base: &Path, directory: &str, name: &str) -> Result<PathBuf> {
    let name = canonical(name)?;
    let directory = base.join(directory);
    Ok(if name.contains('/') {
        directory.join(name.replace('/', &SLASH.to_string()))
    } else {
        directory.join(&*name)
    })
}

/// The name of an existing store entry.
pub(crate) fn from_entry(file: std::ffi::OsString) -> Result<String> {
    let name = file.into_string().ok().context("invalid tag filename")?;
    Ok(if name.contains(SLASH) {
        name.replace(SLASH, "/")
    } else {
        name
    })
}

/// `demo` and `demo:latest` refer to the same image unless both exist.
pub(crate) fn alternate(name: &str) -> Option<String> {
    if name.contains('@') {
        return None;
    }
    match split_tag(name) {
        (repository, Some("latest")) => Some(repository.to_owned()),
        (repository, None) => Some(format!("{repository}:latest")),
        _ => None,
    }
}

/// Where an image lives: registry, repository path and version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Remote {
    pub registry: String,
    pub path: String,
    pub tag: Option<String>,
    pub digest: Option<String>,
}

impl Remote {
    pub fn parse(name: &str) -> Result<Self> {
        ensure!(
            name.len() <= 2 * MAX && full(name),
            "expected a registry reference without URL scheme or credentials, found {name:?}"
        );
        let name = familiar(name);
        let (tagged, digest) = match name.split_once('@') {
            Some((tagged, digest)) => (tagged, Some(digest.to_ascii_lowercase())),
            None => (name, None),
        };
        let (repository, tag) = split_tag(tagged);
        let (registry, path) = match repository.split_once('/') {
            Some((first, path)) if is_registry(first) => (first, path.to_owned()),
            Some(_) => ("docker.io", repository.to_owned()),
            None => ("docker.io", format!("library/{repository}")),
        };
        Ok(Self {
            registry: registry.to_owned(),
            path,
            tag: tag.map(str::to_owned),
            digest,
        })
    }

    /// What to ask the registry for.
    pub fn reference(&self) -> &str {
        self.digest
            .as_deref()
            .or(self.tag.as_deref())
            .unwrap_or("latest")
    }

    /// The repository as users write it.
    pub fn familiar(&self) -> String {
        if self.registry == "docker.io" {
            familiar(&self.path).to_owned()
        } else {
            format!("{}/{}", self.registry, self.path)
        }
    }

    /// The local name for a pulled image.
    pub fn local(&self) -> String {
        let repository = self.familiar();
        match &self.digest {
            Some(digest) => format!("{repository}@{digest}"),
            None => format!("{repository}:{}", self.reference()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spellings_of_one_image_share_one_entry() -> Result<()> {
        let digest = format!("sha256:{}", "a".repeat(64));
        for (name, stored) in [
            ("demo", "demo"),
            ("App:V1", "App:V1"),
            ("docker.io/library/alpine:3.22", "alpine:3.22"),
            ("index.docker.io/library/alpine", "alpine"),
            ("library/alpine", "alpine"),
            ("docker.io/team/app:v1", "team/app:v1"),
            ("library/team/app", "library/team/app"),
            ("localhost:5000/library/app", "localhost:5000/library/app"),
            ("Registry.example/a/b__c:V_1", "Registry.example/a/b__c:V_1"),
            ("[::1]:5000/app:v1", "[::1]:5000/app:v1"),
        ] {
            assert_eq!(canonical(name)?, stored, "{name}");
            let path = entry(Path::new("/s"), "tags", name)?;
            assert_eq!(path.parent(), Some(Path::new("/s/tags")));
            let file = path.file_name().unwrap().to_owned();
            assert_eq!(from_entry(file)?, stored);
        }
        let pinned = canonical(&format!("docker.io/team/app:v1@{digest}"))?.into_owned();
        assert_eq!(pinned, format!("team/app@{digest}"));
        assert_eq!(canonical(&format!("alpine@{digest}"))?[..7], *"alpine@");
        assert!(validate_new(&pinned).is_err());
        assert!(alternate(&pinned).is_none());
        assert_eq!(
            alternate("localhost:5000/app").unwrap(),
            "localhost:5000/app:latest"
        );
        assert_eq!(alternate("team/app:latest").unwrap(), "team/app");
        assert_eq!(alternate("app:v1"), None);
        Ok(())
    }

    #[test]
    fn reject_names_that_could_leave_the_store_or_collide() {
        let long = format!("example.com/{}", "a/".repeat(130) + "b");
        for name in [
            "",
            "/a",
            "a/",
            "a//b",
            "../a",
            "a/../b",
            "a/./b",
            "a+b",
            "a/b+c",
            "a/B",
            "a/b:",
            "a/b:-x",
            "a/b:x:y",
            "a/b:x/y:",
            "https://example.com/a",
            "user@example.com/a",
            "host:port/a",
            "host:99999/a",
            "-host.example/a",
            "[::1/a",
            "[zz]/a",
            "docker.io/",
            "app@sha256:12",
            "app@md5:aaaa",
            "a/b\n",
            &long,
        ] {
            assert!(validate(name).is_err(), "{name}");
        }
    }
}
