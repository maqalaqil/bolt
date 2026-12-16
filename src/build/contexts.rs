//! Extra sources that the command line names for a Dockerfile, from
//! `--build-context NAME=SOURCE`. They take the place of stages and images.
use super::plan::Unsupported;
use anyhow::{ensure, Context, Result};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Named {
    Image(String),
    Directory(PathBuf),
}

const IMAGE: &str = "docker-image://";
const FOREIGN: [&str; 8] = [
    "http://",
    "https://",
    "git://",
    "ssh://",
    "git@",
    "oci-layout://",
    "target:",
    "input:",
];

/// Names of images without what Docker adds to them.
fn plain(name: &str) -> &str {
    let name = name.strip_prefix("docker.io/").unwrap_or(name);
    let name = match name.strip_prefix("library/") {
        Some(official) if !official.contains('/') => official,
        _ => name,
    };
    name.strip_suffix(":latest").unwrap_or(name)
}

pub(super) fn find<'a, T>(contexts: &'a [(String, T)], name: &str) -> Option<(usize, &'a T)> {
    let at = contexts
        .iter()
        .position(|(known, _)| plain(known).eq_ignore_ascii_case(plain(name)))?;
    Some((at, &contexts[at].1))
}

/// A source that needs no directory, or None for a directory.
pub(crate) fn remote(name: &str, source: &str) -> Result<Option<Named>> {
    ensure!(
        !name.is_empty() && !source.is_empty(),
        "expected NAME=SOURCE"
    );
    if let Some(image) = source.strip_prefix(IMAGE) {
        crate::image::name::validate(image)?;
        return Ok(Some(Named::Image(image.to_owned())));
    }
    if name.contains("::") || FOREIGN.iter().any(|start| source.starts_with(start)) {
        return Err(Unsupported(format!("the build context {name}={source}")).into());
    }
    Ok(None)
}

pub(super) fn parse(text: &str) -> Result<(String, Named)> {
    let (name, source) = text.split_once('=').context("expected NAME=SOURCE")?;
    let named = match remote(name, source)? {
        Some(named) => named,
        None => {
            let path = fs::canonicalize(Path::new(source))
                .with_context(|| format!("locating the build context {name}"))?;
            ensure!(path.is_dir(), "the build context {name} is not a directory");
            Named::Directory(path)
        }
    };
    Ok((name.to_owned(), named))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_are_told_apart_and_names_are_compared_as_docker_does() {
        let (name, image) = parse("base=docker-image://alpine:3.22").unwrap();
        assert_eq!(image, Named::Image("alpine:3.22".into()));
        let contexts = [(name, image), parse("docker.io/library/alpine=/").unwrap()];
        assert_eq!(contexts[1].1, Named::Directory("/".into()));
        for (wanted, found) in [
            ("BASE", Some(0)),
            ("alpine:latest", Some(1)),
            ("library/alpine", Some(1)),
            ("alpine:3.22", None),
            ("other/alpine", None),
        ] {
            assert_eq!(find(&contexts, wanted).map(|(at, _)| at), found, "{wanted}");
        }
        for bad in [
            "a",
            "=/",
            "a=",
            "a=/does/not/exist",
            "a=docker-image://No Name",
        ] {
            assert!(!parse(bad).unwrap_err().is::<Unsupported>(), "{bad}");
        }
        for foreign in ["a=https://x/y.git", "a=oci-layout://x", "a::linux/arm64=/"] {
            assert!(parse(foreign).unwrap_err().is::<Unsupported>(), "{foreign}");
        }
    }
}
