//! `bolt scan` finds known vulnerabilities in a local image with Grype. The
//! image is handed over as an image, in a temporary OCI layout. Grype finds
//! fewer packages in a plain directory, where it ignores installed language
//! packages such as those under node_modules.
mod history;
use crate::{doctor::probe::Scratch, image, runtime::identity};
use anyhow::{bail, ensure, Context, Result};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::{self, BufWriter, Read, Write},
    path::Path,
    process::Command,
};

const USAGE: &str =
    "usage: bolt scan [--json] [--only-fixed] [--fail-on SEVERITY] | --history [--json] IMAGE";
// Grype found something at or above the severity of --fail-on.
const FOUND: i32 = 2;
const SEVERITIES: [&str; 5] = ["negligible", "low", "medium", "high", "critical"];

#[derive(Debug, Default, PartialEq)]
struct Options {
    json: bool,
    only_fixed: bool,
    history: bool,
    fail_on: Option<String>,
    image: String,
}

fn parse(args: Vec<OsString>) -> Result<Options> {
    let mut options = Options::default();
    let mut image = None;
    let mut args = args.into_iter().map(OsString::into_string);
    while let Some(arg) = args.next() {
        let arg = arg.map_err(|_| anyhow::anyhow!("arguments must be UTF-8"))?;
        let level = match arg.as_str() {
            "--json" => {
                options.json = true;
                continue;
            }
            "--only-fixed" => {
                options.only_fixed = true;
                continue;
            }
            "--history" => {
                options.history = true;
                continue;
            }
            "--fail-on" => match args.next() {
                Some(Ok(level)) => level,
                _ => bail!(USAGE),
            },
            _ => match arg.strip_prefix("--fail-on=") {
                Some(level) => level.to_owned(),
                None if arg.starts_with('-') => bail!("unsupported option {arg}. {USAGE}"),
                None => {
                    ensure!(image.replace(arg).is_none(), USAGE);
                    continue;
                }
            },
        };
        ensure!(
            SEVERITIES.contains(&level.as_str()),
            "expected --fail-on with one of {}",
            SEVERITIES.join(", ")
        );
        options.fail_on = Some(level);
    }
    options.image = image.context(USAGE)?;
    ensure!(
        !options.history || !(options.only_fixed || options.fail_on.is_some()),
        "--history only reads earlier scans. Use it without --only-fixed and --fail-on"
    );
    Ok(options)
}

pub fn execute(store: &Path, args: Vec<OsString>) -> Result<i32> {
    let options = parse(args)?;
    if options.history {
        history::show(store, &options.image, options.json)?;
        return Ok(0);
    }
    let image = image::resolve(store, &options.image)?;
    // Check for the scanner before copying a large image.
    let found = Command::new("grype").arg("--version").output();
    ensure!(
        found.is_ok_and(|out| out.status.success()),
        "bolt scan needs Grype on PATH. Install it from https://github.com/anchore/grype/releases"
    );
    // Ctrl+C stops Grype, which shares the terminal. This process has to
    // survive it to remove the copy. A handler, unlike SIG_IGN, is reset in
    // programs started from here.
    extern "C" fn interrupted(_: libc::c_int) {}
    // SAFETY: the handler does nothing and the client is single threaded.
    unsafe {
        libc::signal(
            libc::SIGINT,
            interrupted as extern "C" fn(libc::c_int) as libc::sighandler_t,
        )
    };
    let scratch = Scratch::within(store, ".scan")?;
    layout(store, &image.root, &scratch.0)?;
    let mut source = OsString::from("oci-dir:");
    source.push(&scratch.0);
    let mut grype = Command::new("grype");
    let report = scratch.0.join("report.json");
    let mut copy = OsString::from("json=");
    copy.push(&report);
    grype
        .arg(source)
        .args(["--name", &options.image])
        .args(["-o", if options.json { "json" } else { "table" }])
        .arg("-o")
        .arg(copy)
        .env("GRYPE_CHECK_FOR_APP_UPDATE", "false");
    if options.only_fixed {
        grype.arg("--only-fixed");
    }
    if let Some(level) = &options.fail_on {
        grype.args(["--fail-on", level]);
    }
    let status = grype.status().context("running grype")?;
    let code = status.code().context("grype was interrupted")?;
    if code == 0 || (code == FOUND && options.fail_on.is_some()) {
        // The scan itself is complete. Its result must not depend on this.
        let id = format!("sha256:{}", image.id());
        let kept = history::Record::read(&report, id, options.only_fixed)
            .and_then(|record| history::add(store, &options.image, record));
        if let Err(e) = kept {
            eprintln!("bolt: the scan is missing in the history: {e:#}");
        }
    }
    Ok(code)
}

/// Write an OCI layout with one uncompressed layer.
fn layout(store: &Path, root: &Path, out: &Path) -> Result<()> {
    let blobs = out.join("blobs/sha256");
    fs::create_dir_all(&blobs)?;
    let layer = out.join("layer");
    archive(store, root, &layer)?;
    let (digest, size) = hash(File::open(&layer)?)?;
    fs::rename(&layer, blobs.join(&digest))?;
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "amd64",
        other => other,
    };
    let blob = |text: String| -> Result<(String, u64)> {
        let (digest, size) = hash(text.as_bytes())?;
        fs::write(blobs.join(&digest), text)?;
        Ok((digest, size))
    };
    let config = json!({
        "architecture": arch, "os": "linux", "config": {},
        "rootfs": {"type": "layers", "diff_ids": [format!("sha256:{digest}")]},
    });
    let (config, config_size) = blob(config.to_string())?;
    let manifest = json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": {
            "mediaType": "application/vnd.oci.image.config.v1+json",
            "digest": format!("sha256:{config}"), "size": config_size,
        },
        "layers": [{
            "mediaType": "application/vnd.oci.image.layer.v1.tar",
            "digest": format!("sha256:{digest}"), "size": size,
        }],
    });
    let (manifest, manifest_size) = blob(manifest.to_string())?;
    let index = json!({
        "schemaVersion": 2,
        "manifests": [{
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "digest": format!("sha256:{manifest}"), "size": manifest_size,
        }],
    });
    fs::write(out.join("index.json"), index.to_string())?;
    fs::write(out.join("oci-layout"), r#"{"imageLayoutVersion":"1.0.0"}"#)?;
    Ok(())
}

fn hash(mut input: impl Read) -> Result<(String, u64)> {
    let mut hash = Sha256::new();
    let size = io::copy(&mut input, &mut hash)?;
    Ok((format!("{:x}", hash.finalize()), size))
}

/// Files of other container users can be unreadable for this account. Copy
/// them in a child that joins the mapped namespace, so Grype itself runs
/// with no more rights than the user has.
fn archive(store: &Path, root: &Path, layer: &Path) -> Result<()> {
    // SAFETY: the client is single threaded and the child never returns.
    let pid = unsafe { libc::fork() };
    ensure!(pid >= 0, io::Error::last_os_error());
    if pid == 0 {
        // SAFETY: restore the default so that Ctrl+C ends the copy.
        unsafe { libc::signal(libc::SIGINT, libc::SIG_DFL) };
        let copy = || -> Result<()> {
            identity::enter(store)?;
            let mut tar = tar::Builder::new(BufWriter::new(File::create_new(layer)?));
            tar.follow_symlinks(false);
            append(&mut tar, root, root)?;
            tar.into_inner()?.flush()?;
            Ok(())
        };
        let result = copy();
        if let Err(e) = &result {
            eprintln!("bolt: copying the image: {e:#}");
        }
        // SAFETY: end the child without running the parent's destructors.
        unsafe { libc::_exit(i32::from(result.is_err())) }
    }
    let mut status = 0;
    // SAFETY: wait only for the child forked above.
    while unsafe { libc::waitpid(pid, &mut status, 0) } < 0 {
        let error = io::Error::last_os_error();
        ensure!(error.kind() == io::ErrorKind::Interrupted, error);
    }
    ensure!(status == 0, "could not copy the image for the scan");
    Ok(())
}

fn append(tar: &mut tar::Builder<impl Write>, root: &Path, dir: &Path) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        let name = path.strip_prefix(root)?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            tar.append_dir(name, &path)?;
            append(tar, root, &path)?;
        } else if kind.is_file() || kind.is_symlink() {
            tar.append_path_with_name(&path, name)
                .with_context(|| format!("reading {}", path.display()))?;
        }
        // Sockets, pipes and devices hold no packages.
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(text: &str) -> Result<Options> {
        parse(text.split_whitespace().map(OsString::from).collect())
    }

    #[test]
    fn options_are_checked_before_the_scan() {
        let expected = Options {
            json: true,
            only_fixed: true,
            history: false,
            fail_on: Some("high".into()),
            image: "web:1".into(),
        };
        let parsed = options("--json --only-fixed --fail-on high web:1").unwrap();
        assert_eq!(parsed, expected);
        assert_eq!(options("web:1 --fail-on=low").unwrap().image, "web:1");
        assert!(options("--history --json web:1").unwrap().history);
        for bad in [
            "",
            "a b",
            "--fail-on",
            "--fail-on bad a",
            "--quiet a",
            "--history --only-fixed a",
            "--history --fail-on low a",
        ] {
            assert!(options(bad).is_err(), "{bad}");
        }
    }
}
