//! The pinned BuildKit release.
use super::Home;
use crate::registry::{
    http::{Client, Url},
    settings::Settings,
};
use anyhow::{bail, ensure, Context, Result};
use std::{
    fs::{self, DirBuilder, File},
    io::{self, Read, Seek},
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
};

pub const VERSION: &str = "0.35.2";
/// The archive's platform and SHA-256 digest.
const ARCHIVE: (&str, &str) = if cfg!(target_arch = "x86_64") {
    (
        "amd64",
        "4c4f173e211d644cc02b04f6af5701d570888edcc28509e2b2835fa1cff49b67",
    )
} else {
    (
        "arm64",
        "57def7822b3159b49843bcce41adde80f5622d0f28352acd5779a082b6ab9eb1",
    )
};
const PROGRAMS: [&str; 3] = ["buildkitd", "buildctl", "buildkit-runc"];
const MAX_ARCHIVE: u64 = 512 << 20;

pub fn directory(home: &Home) -> PathBuf {
    home.data.join(format!("buildkit-{VERSION}"))
}

pub fn program(home: &Home, name: &str) -> PathBuf {
    directory(home).join(name)
}

pub fn installed(home: &Home) -> bool {
    directory(home).is_dir()
}

/// A directory that disappears unless it is renamed.
struct Stage(PathBuf);

impl Stage {
    fn new(home: &Home) -> Result<Self> {
        let path = home.data.join(format!("new-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn download(home: &Home) -> Result<()> {
    // Several builds can need it at the same time.
    let _lock = home.lock("install.lock", libc::LOCK_EX)?;
    if installed(home) {
        return Ok(());
    }
    let (platform, _) = ARCHIVE;
    let address = format!("https://github.com/moby/buildkit/releases/download/v{VERSION}/buildkit-v{VERSION}.linux-{platform}.tar.gz");
    eprintln!("bolt: downloading BuildKit {VERSION} (about 95 MB, only once)");
    let client = Client::new(Settings::load()?.only_verified());
    let mut reply = client
        .get(&Url::parse(&address)?, &[])
        .with_context(|| format!("downloading {address}"))?;
    ensure!(
        reply.status == 200,
        "downloading {address}: invalid response status {}",
        reply.status
    );
    let stage = Stage::new(home)?;
    let path = stage.0.join("archive");
    let mut file = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)?;
    io::copy(&mut (&mut reply).take(MAX_ARCHIVE), &mut file)?;
    unpack(home, &stage, file)
}

/// Install an archive of the same release that came another way.
pub fn install(home: &Home, archive: File) -> Result<()> {
    let _lock = home.lock("install.lock", libc::LOCK_EX)?;
    if installed(home) {
        return Ok(());
    }
    unpack(home, &Stage::new(home)?, archive)
}

fn check(archive: &mut File) -> Result<()> {
    archive.rewind()?;
    let digest = crate::image::digest::copy(&mut *archive, &mut io::sink())?;
    let (platform, expected) = ARCHIVE;
    ensure!(
        digest == expected,
        "expected the archive buildkit-v{VERSION}.linux-{platform}.tar.gz with SHA-256 {expected}"
    );
    Ok(archive.rewind()?)
}

fn unpack(home: &Home, stage: &Stage, mut archive: File) -> Result<()> {
    check(&mut archive)?;
    let target = stage.0.join("programs");
    DirBuilder::new().mode(0o700).create(&target)?;
    let mut found = 0;
    let reader = flate2::read::GzDecoder::new(io::BufReader::new(archive));
    for entry in tar::Archive::new(reader).entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let Some(name) = PROGRAMS
            .iter()
            .find(|name| path == Path::new("bin").join(name))
        else {
            continue;
        };
        let mut file = File::create_new(target.join(name))?;
        io::copy(&mut entry, &mut file)?;
        file.set_permissions(fs::Permissions::from_mode(0o755))?;
        // An empty program must not look installed after a power cut.
        file.sync_all()?;
        found += 1;
    }
    if found != PROGRAMS.len() {
        bail!("the BuildKit archive is incomplete");
    }
    File::open(&target)?.sync_all()?;
    fs::rename(target, directory(home)).context("installing BuildKit")?;
    // Programs of earlier versions are of no use any more.
    for entry in fs::read_dir(&home.data)? {
        let path = entry?.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if name.starts_with("buildkit-") && path != directory(home) {
            fs::remove_dir_all(path)?;
        }
    }
    Ok(())
}
