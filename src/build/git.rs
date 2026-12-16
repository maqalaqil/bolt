//! Git repositories as sources of ADD. The host's `git` does the transfer,
//! without the settings, hooks or credentials of whoever runs it.
use super::{plan::Unsupported, state::is_commit};
use anyhow::{bail, ensure, Context, Result};
use std::{
    ffi::OsStr,
    fs,
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Output, Stdio},
};

/// `https://host/repository.git#REF:DIRECTORY`, or the same as a query.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Address {
    url: String,
    reference: Option<String>,
    pub directory: String,
}

impl Address {
    pub fn parse(text: &str) -> Result<Self> {
        if text.starts_with("ssh://") || text.starts_with("git@") {
            return Err(Unsupported("a Git repository over SSH".into()).into());
        }
        let (text, fragment) = text.split_once('#').unwrap_or((text, ""));
        let (url, query) = text.split_once('?').unwrap_or((text, ""));
        let (reference, directory) = fragment.split_once(':').unwrap_or((fragment, ""));
        let mut address = Self {
            url: url.to_owned(),
            reference: (!reference.is_empty()).then(|| reference.to_owned()),
            directory: directory.to_owned(),
        };
        for pair in query.split('&').filter(|pair| !pair.is_empty()) {
            match pair.split_once('=').unwrap_or((pair, "")) {
                ("ref", value) => address.reference = Some(value.to_owned()),
                ("branch", value) => address.reference = Some(format!("refs/heads/{value}")),
                ("tag", value) => address.reference = Some(format!("refs/tags/{value}")),
                ("subdir", value) => address.directory = value.to_owned(),
                (name, _) => {
                    return Err(Unsupported(format!("{name} in a Git address")).into());
                }
            }
        }
        let reference = address.reference.as_deref().unwrap_or("HEAD");
        ensure!(
            !reference.starts_with('-') && !reference.contains(|c: char| c.is_ascii_control()),
            "invalid Git reference {reference:?}"
        );
        Ok(address)
    }

    /// The commit that the address names right now.
    pub fn resolve(&self) -> Result<String> {
        let wanted = self.reference.as_deref().unwrap_or("HEAD");
        if is_commit(wanted) && wanted.len() >= 40 {
            return Ok(wanted.to_owned());
        }
        let peeled = format!("{wanted}^{{}}");
        let output = git(None, ["ls-remote", "--", &self.url, wanted, &peeled])?;
        find(&output, wanted).with_context(|| format!("{} has no reference {wanted}", self.url))
    }

    /// Check out `commit` into a new directory.
    pub fn fetch(&self, commit: &str, target: &Path, keep: bool) -> Result<()> {
        fs::create_dir(target)?;
        let run = |args: &[&str]| git(Some(target), args);
        run(&["init", "-q"])?;
        run(&["remote", "add", "--", "origin", &self.url])?;
        // Some servers only give out whole branches.
        if run(&["fetch", "-q", "--depth=1", "--no-tags", "origin", commit]).is_err() {
            let all = "+refs/heads/*:refs/remotes/origin/*";
            run(&["fetch", "-q", "--tags", "origin", all])?;
        }
        run(&["-c", "advice.detachedHead=false", "checkout", "-q", commit])?;
        let modules = ["submodule", "update", "-q", "--init", "--recursive"];
        if run(&[&modules[..], &["--depth=1"]].concat()).is_err() {
            run(&modules)?;
        }
        if !keep {
            fs::remove_dir_all(target.join(".git"))?;
        }
        Ok(())
    }
}

/// Docker prefers a branch to a tag of the same name.
fn find(lines: &str, wanted: &str) -> Option<String> {
    let known: Vec<(&str, &str)> = lines
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .collect();
    let short = wanted.strip_prefix("refs/").unwrap_or(wanted);
    [
        format!("refs/heads/{wanted}"),
        format!("refs/tags/{wanted}^{{}}"),
        format!("refs/tags/{wanted}"),
        format!("refs/{short}^{{}}"),
        format!("refs/{short}"),
        wanted.to_owned(),
    ]
    .iter()
    .find_map(|name| known.iter().find(|(_, known)| known == name))
    .map(|(commit, _)| (*commit).to_owned())
    .filter(|commit| is_commit(commit))
}

fn git<S: AsRef<OsStr>>(
    directory: Option<&Path>,
    args: impl IntoIterator<Item = S>,
) -> Result<String> {
    let mut command = Command::new("git");
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            command.env_remove(name);
        }
    }
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "true")
        .env("GIT_ALLOW_PROTOCOL", "http:https:git")
        .env("HOME", "/nonexistent")
        .stdin(Stdio::null())
        .args(args);
    if let Some(directory) = directory {
        command.current_dir(directory);
    }
    // SAFETY: one system call, without memory or locks.
    unsafe {
        command.pre_exec(|| {
            // A cancelled build also ends its downloads.
            match libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) {
                0 => Ok(()),
                _ => Err(std::io::Error::last_os_error()),
            }
        });
    }
    let Output {
        status,
        stdout,
        stderr,
    } = match command.output() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(Unsupported("a Git repository without git on this machine".into()).into());
        }
        output => output.context("starting git")?,
    };
    if !status.success() {
        bail!("git: {}", String::from_utf8_lossy(&stderr).trim());
    }
    Ok(String::from_utf8_lossy(&stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_name_a_reference_and_a_directory() {
        for (text, reference, directory) in [
            ("https://h/r.git", None, ""),
            ("https://h/r.git#v1", Some("v1"), ""),
            ("https://h/r.git#v1:a/b", Some("v1"), "a/b"),
            ("https://h/r.git#:a", None, "a"),
            ("https://h/r.git?tag=v1&subdir=a", Some("refs/tags/v1"), "a"),
        ] {
            let address = Address::parse(text).unwrap();
            assert_eq!(address.url, "https://h/r.git");
            assert_eq!(address.reference.as_deref(), reference, "{text}");
            assert_eq!(address.directory, directory, "{text}");
        }
        for text in ["git@h:r.git", "ssh://h/r.git", "https://h/r.git?x=1"] {
            let error = Address::parse(text).unwrap_err();
            assert!(error.is::<Unsupported>(), "{text}");
        }
        assert!(Address::parse("https://h/r.git#--upload-pack=x").is_err());
    }

    #[test]
    fn branches_win_and_tags_are_followed_to_their_commit() {
        let commit = |digit: &str| digit.repeat(40);
        let lines = [
            ("1", "HEAD"),
            ("2", "refs/heads/both"),
            ("3", "refs/tags/both"),
            ("4", "refs/tags/v1"),
            ("5", "refs/tags/v1^{}"),
        ]
        .map(|(digit, name)| format!("{}\t{name}\n", commit(digit)))
        .concat();
        for (wanted, digit) in [
            ("HEAD", "1"),
            ("both", "2"),
            ("refs/tags/both", "3"),
            ("tags/both", "3"),
            ("v1", "5"),
            ("refs/tags/v1", "5"),
        ] {
            assert_eq!(find(&lines, wanted), Some(commit(digit)), "{wanted}");
        }
        assert_eq!(find(&lines, "v"), None);
    }
}
