//! Connected containers get their own /etc/hosts and /etc/hostname, as in
//! Docker. The files live on the private /dev and are never written to the
//! image or its writable layer.
use crate::mounts;
use anyhow::{Context, Result};
use std::{
    fs::{self, File},
    io::Write,
    net::Ipv4Addr,
    path::Path,
};

const FILES: [&str; 2] = ["hosts", "hostname"];
const COMMON: &str = "127.0.0.1\tlocalhost
::1\tlocalhost ip6-localhost ip6-loopback
fe00::\tip6-localnet
ff00::\tip6-mcastprefix
ff02::1\tip6-allnodes
ff02::2\tip6-allrouters
";

/// A read-only image tree cannot gain missing files to mount over.
pub(super) fn targets_exist(image: &Path) -> bool {
    FILES.iter().all(|name| {
        fs::symlink_metadata(image.join("etc").join(name)).is_ok_and(|file| !file.is_dir())
    })
}

/// Open the file to mount over, creating it where the image has none. Return
/// nothing for a symlink, which points the name elsewhere on purpose.
fn target(root: &Path, name: &str) -> Result<Option<File>> {
    match super::resolver::destination(File::open(root)?, name) {
        Ok(target) => Ok(Some(target)),
        Err(_)
            if fs::symlink_metadata(root.join("etc").join(name))
                .is_ok_and(|file| file.is_symlink()) =>
        {
            Ok(None)
        }
        Err(error) => Err(error).with_context(|| format!("preparing /etc/{name}")),
    }
}

/// Add missing files to the writable layer before it can become read-only.
pub(super) fn prepare(root: &Path) -> Result<()> {
    FILES
        .iter()
        .try_for_each(|name| target(root, name).map(drop))
}

/// Called in the new root, before anything can run inside it.
pub(super) fn install(job: &super::Job, address: Ipv4Addr) -> Result<()> {
    let own = |target: &Path| {
        let volumes = job.mounts.iter().map(|mount| mount.target());
        let prepared = job.prepared.iter().map(|mount| mount.target());
        volumes
            .chain(prepared)
            .any(|mount| target.starts_with(mount))
    };
    let hosts = format!("{COMMON}{address}\t{}\n", job.hostname);
    let hostname = format!("{}\n", job.hostname);
    for (name, text) in FILES.into_iter().zip([hosts, hostname]) {
        // A volume over /etc brings files of its own, and so can a build
        // step. Nothing can be mounted over the files made here.
        if own(&Path::new("/etc").join(name)) {
            continue;
        }
        let Some(target) = target(Path::new("."), name)? else {
            continue;
        };
        let staged = Path::new("dev").join(name);
        let mut source = File::create_new(&staged)?;
        source.write_all(text.as_bytes())?;
        mounts::attach(source, target, job.read_only)?;
        // The mount keeps the file.
        fs::remove_file(staged)?;
    }
    Ok(())
}
