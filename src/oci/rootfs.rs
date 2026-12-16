//! Build the container's filesystem tree from the bundle, in the mount
//! namespace of the container and before its root becomes the root.
use super::{
    config::{Config, Device, Mount},
    options::Options,
    sys::{self, c, check},
};
use anyhow::{bail, ensure, Context, Result};
use std::{
    fs::File,
    io,
    os::{
        fd::AsRawFd,
        unix::fs::{FileTypeExt, MetadataExt},
    },
    path::{Path, PathBuf},
};

const DEVICES: [&str; 6] = [
    "/dev/null",
    "/dev/zero",
    "/dev/full",
    "/dev/random",
    "/dev/urandom",
    "/dev/tty",
];
const LINKS: [(&str, &str); 4] = [
    ("/proc/self/fd", "fd"),
    ("/proc/self/fd/0", "stdin"),
    ("/proc/self/fd/1", "stdout"),
    ("/proc/self/fd/2", "stderr"),
];
const CGROUPS: &str = "/sys/fs/cgroup";

/// Open a path of the host or of the container without using its content.
fn place(path: impl AsRef<Path>) -> Result<File> {
    let path = path.as_ref();
    let name = c(path)?;
    // OpenOptions cannot do this: with musl it drops O_PATH, and opening a
    // device can fail or have an effect.
    // SAFETY: a live, terminated path. The kernel returns a new descriptor.
    sys::owned(unsafe { libc::open(name.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) }.into())
        .with_context(|| format!("opening {path:?}"))
}

pub(super) struct Tree {
    root: File,
    /// Mounts that stay writable until everything below them exists.
    protect: Vec<PathBuf>,
}

impl Tree {
    pub fn open(rootfs: &Path) -> Result<Self> {
        // Later mounts must not reach the host. Those of the host may still
        // appear below a bind mount that asks for this.
        let detach = libc::MS_REC | libc::MS_SLAVE;
        sys::mount(c"none", c"/", c"", detach, None).context("separating the mount namespace")?;
        let directory = place(rootfs)?;
        let root = sys::copy_mount(&directory, true).context("copying the mount of the root")?;
        sys::attach_mount(&root, &directory).context("mounting the root filesystem")?;
        Ok(Self {
            root,
            protect: Vec::new(),
        })
    }

    fn find(&self, path: &Path) -> io::Result<File> {
        sys::open_in(&self.root, path, libc::O_PATH)
    }

    /// The content of a small file, or nothing if there is none.
    pub fn read(&self, path: &str) -> Vec<u8> {
        use io::Read;
        let mut data = Vec::new();
        let flags = libc::O_RDONLY | libc::O_NONBLOCK;
        if let Ok(file) = sys::open_in(&self.root, Path::new(path), flags) {
            if file.metadata().is_ok_and(|m| m.is_file())
                && file.take(4 << 20).read_to_end(&mut data).is_err()
            {
                data.clear();
            }
        }
        data
    }

    /// Open a mount point and create what is missing of it.
    fn ensure(&self, path: &Path, directory: bool) -> Result<File> {
        match self.find(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            result => return result.with_context(|| format!("opening {path:?} in the container")),
        }
        let (parent, name) = path
            .parent()
            .zip(path.file_name())
            .with_context(|| format!("invalid path {path:?} in the container"))?;
        let parent = self.ensure(parent, true)?;
        let name = c(Path::new(name))?;
        // SAFETY: a live directory and a single terminated name.
        check(unsafe {
            if directory {
                libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o755)
            } else {
                libc::mknodat(parent.as_raw_fd(), name.as_ptr(), libc::S_IFREG | 0o644, 0)
            }
        })
        .with_context(|| format!("creating {path:?} in the container"))?;
        Ok(self.find(path)?)
    }

    pub fn populate(&mut self, config: &Config, bundle: &Path) -> Result<()> {
        for mount in &config.mounts {
            self.mount(mount, bundle)
                .with_context(|| format!("mounting {:?}", mount.destination))?;
        }
        let dev = Path::new("/dev");
        // A caller that shares a host directory as /dev manages it itself.
        let shared = config.mounts.iter().any(|mount| {
            let binds = |option: &String| option == "bind" || option == "rbind";
            mount.destination.components().eq(dev.components()) && mount.options.iter().any(binds)
        });
        if !shared {
            self.devices(&config.linux.devices)?;
        }
        for (key, value) in &config.linux.sysctl {
            let path = format!("/proc/sys/{}", key.replace('.', "/"));
            std::fs::write(path, value).with_context(|| format!("setting the sysctl {key}"))?;
        }
        if let Some(process) = &config.process {
            self.ensure(&process.cwd, true)?;
        }
        Ok(())
    }

    fn mount(&mut self, mount: &Mount, bundle: &Path) -> Result<()> {
        let options = Options::parse(&mount.options)?;
        let path = Path::new("/").join(&mount.destination);
        ensure!(
            path.file_name().is_some(),
            "invalid destination for a mount"
        );
        if options.remount {
            let target = self.find(&path)?;
            return Self::change(&target, &options);
        }
        if options.bind {
            return self.bind(&place(bundle.join(&mount.source))?, &path, &options);
        }
        let target = self.ensure(&path, true)?;
        if mount.kind == "cgroup" || mount.kind == "cgroup2" {
            return self.cgroups(&target, &path, &options);
        }
        let mut data = options.data.clone();
        let mut flags = options.flags();
        if mount.kind == "tmpfs" {
            if !data.iter().any(|option| option.starts_with("mode=")) {
                data.push(format!("mode={:o}", target.metadata()?.mode() & 0o7777));
            }
            if options.read_only() {
                flags &= !libc::MS_RDONLY;
                self.protect.push(path.clone());
            }
        }
        sys::enter(&target)?;
        let data = (!data.is_empty()).then(|| c(data.join(","))).transpose()?;
        let (source, kind) = (c(&mount.source)?, c(&mount.kind)?);
        sys::mount(&source, c".", &kind, flags, data.as_deref())
            .with_context(|| format!("mounting the {:?} filesystem", mount.kind))?;
        self.propagate(&path, &options)
    }

    fn propagate(&self, path: &Path, options: &Options) -> Result<()> {
        if options.propagation.is_empty() {
            return Ok(());
        }
        let mount = self.find(path)?;
        for (kind, recursive) in &options.propagation {
            sys::set_attributes(&mount, 0, 0, *kind, *recursive)
                .context("changing the mount propagation")?;
        }
        Ok(())
    }

    fn change(mount: &File, options: &Options) -> Result<()> {
        let ((set, clear), tree) = (options.single, options.tree);
        sys::set_attributes(mount, tree.0, tree.1, 0, true)
            .and_then(|()| sys::set_attributes(mount, set, clear, 0, false))
            .context("changing the attributes of the mount")
    }

    fn bind(&self, source: &File, path: &Path, options: &Options) -> Result<()> {
        let target = self.ensure(path, source.metadata()?.is_dir())?;
        let tree = sys::copy_mount(source, options.recursive_bind)
            .context("copying the mount of the source")?;
        Self::change(&tree, options)?;
        sys::attach_mount(&tree, &target).context("attaching the source")?;
        self.propagate(path, options)
    }

    fn cgroups(&self, target: &File, path: &Path, options: &Options) -> Result<()> {
        ensure!(
            Path::new(CGROUPS).join("cgroup.controllers").exists(),
            "a cgroup mount needs a host with cgroup v2"
        );
        sys::enter(target)?;
        match sys::mount(c"cgroup", c".", c"cgroup2", options.flags(), None) {
            Ok(()) => self.propagate(path, options),
            // The kernel allows only the view of the whole host, which is of
            // no use to the container. Other runtimes hide it as well.
            Err(e) if matches!(e.raw_os_error(), Some(libc::EPERM | libc::EBUSY)) => {
                empty_directory().context("hiding the cgroups of the host")
            }
            Err(e) => Err(e).context("mounting the cgroup2 filesystem"),
        }
    }

    fn devices(&self, extra: &[Device]) -> Result<()> {
        let dev = self.ensure(Path::new("/dev"), true)?;
        for name in DEVICES {
            self.device(Path::new(name))?;
        }
        for device in extra {
            let path = &device.path;
            self.extra(device)
                .with_context(|| format!("adding the device {path:?}"))?;
        }
        for (source, name) in LINKS {
            if self.find(Path::new("/proc/self")).is_ok() {
                link(&dev, source, name)?;
            }
        }
        if self.find(Path::new("/proc/kcore")).is_ok() {
            link(&dev, "/proc/kcore", "core")?;
        }
        if self.find(Path::new("/dev/pts/ptmx")).is_ok() {
            link(&dev, "pts/ptmx", "ptmx")?;
        }
        Ok(())
    }

    /// Nobody can create device nodes in a user namespace, so the container
    /// gets the one of the host.
    fn device(&self, path: &Path) -> Result<()> {
        self.bind(&place(path)?, path, &Options::default())
    }

    fn extra(&self, device: &Device) -> Result<()> {
        ensure!(
            device.path.starts_with("/dev"),
            "only devices below /dev are supported"
        );
        let host = place(&device.path).context("the host has no such device")?;
        let metadata = host.metadata()?;
        let kind = metadata.file_type();
        let same_type = match device.kind.as_str() {
            "c" | "u" => kind.is_char_device(),
            "b" => kind.is_block_device(),
            other => bail!("unsupported device type {other:?}"),
        };
        let number = (
            i64::from(libc::major(metadata.rdev())),
            i64::from(libc::minor(metadata.rdev())),
        );
        ensure!(
            same_type && number == (device.major, device.minor),
            "the host's device has another type or number"
        );
        self.device(&device.path)
    }

    /// Protect what the configuration names, and then the root itself.
    pub fn protect(&self, config: &Config) -> Result<()> {
        let linux = &config.linux;
        for path in &linux.readonly_paths {
            let Some(target) = self.existing(path)? else {
                continue;
            };
            sys::copy_mount(&target, true)
                .and_then(|copy| {
                    sys::set_attributes(&copy, libc::MOUNT_ATTR_RDONLY, 0, 0, true)?;
                    sys::attach_mount(&copy, &target)
                })
                .with_context(|| format!("protecting {path:?}"))?;
        }
        let null = place("/dev/null")?;
        let mut empty = None;
        for path in &linux.masked_paths {
            if let Some(target) = self.existing(path)? {
                self.mask(path, &target, &null, &mut empty)
                    .with_context(|| format!("masking {path:?}"))?;
            }
        }
        let read_only = |mount: &File| {
            sys::set_attributes(mount, libc::MOUNT_ATTR_RDONLY, 0, 0, false)
                .context("making a mount read-only")
        };
        for path in &self.protect {
            read_only(&self.find(path)?)?;
        }
        if config.root.as_ref().is_some_and(|root| root.readonly) {
            read_only(&self.root)?;
        }
        Ok(())
    }

    /// Kernels differ in the files they offer.
    fn existing(&self, path: &Path) -> Result<Option<File>> {
        match self.find(path) {
            Ok(file) => Ok(Some(file)),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                Ok(None)
            }
            Err(e) => Err(e).with_context(|| format!("opening {path:?} in the container")),
        }
    }

    /// Cover a file with /dev/null and directories with one empty directory.
    fn mask(
        &self,
        path: &Path,
        target: &File,
        null: &File,
        empty: &mut Option<File>,
    ) -> Result<()> {
        if !target.metadata()?.is_dir() {
            sys::attach_mount(&sys::copy_mount(null, false)?, target)?;
            return Ok(());
        }
        if let Some(empty) = empty {
            sys::attach_mount(&sys::copy_mount(empty, false)?, target)?;
            return Ok(());
        }
        sys::enter(target)?;
        empty_directory()?;
        *empty = Some(self.find(path)?);
        Ok(())
    }

    /// Make this tree the only one that the process can see.
    pub fn pivot(self, propagation: &str) -> Result<()> {
        let kind = match propagation {
            // Mounts below the root keep the propagation of their source.
            "" | "private" | "rprivate" => libc::MS_PRIVATE,
            "slave" | "rslave" => libc::MS_SLAVE,
            "shared" | "rshared" => libc::MS_SHARED,
            "unbindable" | "runbindable" => libc::MS_UNBINDABLE,
            other => bail!("unknown rootfsPropagation {other:?}"),
        };
        sys::enter(&self.root)?;
        // SAFETY: pivot_root(".", ".") puts the old root over the new one,
        // and the next call removes it again. Paths are static strings.
        unsafe {
            let here = c".".as_ptr();
            check(libc::syscall(libc::SYS_pivot_root, here, here) as i32).context("pivot_root")?;
            check(libc::umount2(here, libc::MNT_DETACH)).context("removing the old root")?;
        }
        std::env::set_current_dir("/")?;
        let recursive = if propagation.starts_with('r') {
            libc::MS_REC
        } else {
            0
        };
        sys::mount(c"none", c"/", c"", kind | recursive, None)
            .context("setting rootfsPropagation")?;
        Ok(())
    }
}

/// Cover the working directory.
fn empty_directory() -> io::Result<()> {
    let flags = libc::MS_RDONLY | libc::MS_NODEV | libc::MS_NOSUID | libc::MS_NOEXEC;
    let data = Some(c"size=4k,nr_inodes=1");
    sys::mount(c"tmpfs", c".", c"tmpfs", flags, data)
}

/// Images can bring their own links, which then stay.
fn link(directory: &File, target: &str, name: &str) -> Result<()> {
    let (target, file) = (c(target)?, c(name)?);
    // SAFETY: a live directory and terminated strings.
    let result =
        check(unsafe { libc::symlinkat(target.as_ptr(), directory.as_raw_fd(), file.as_ptr()) });
    match result {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => {
            Err(e).with_context(|| format!("creating /dev/{name}"))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_is_not_opened_for_reading() {
        use io::Read;
        // The release build uses another C library than most test builds.
        let mut null = place("/dev/null").unwrap();
        let error = null.read(&mut [0]).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::EBADF));
        assert!(place("/dev/missing").is_err());
    }
}
