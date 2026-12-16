//! The canonical tar form of a layer. Its SHA-256 is the layer's diff ID, so
//! the same tree always gives the same bytes: names are sorted, times are
//! whole seconds, and nothing about the build machine is included.
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::HashMap,
    ffi::{CStr, CString, OsStr},
    fs::{self, File, Metadata},
    io::{self, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};

const OPAQUE: &CStr = c"user.overlay.opaque";
const MAX_DEPTH: usize = 4096;
/// The longest name and link that fit the plain header.
const SHORT: usize = 100;
const MAX_PLAIN_ID: u32 = 0o7777777;

pub fn write(tree: &Path, output: impl Write) -> Result<()> {
    let mut writer = Writer {
        tar: tar::Builder::new(output),
        links: HashMap::new(),
    };
    writer.directory(tree, Path::new(""), 0)?;
    writer.tar.finish()?;
    Ok(())
}

struct Writer<W: Write> {
    tar: tar::Builder<W>,
    /// The first name of every file that has several.
    links: HashMap<(u64, u64), PathBuf>,
}

/// Whether this directory hides everything below it.
pub fn is_opaque(path: &Path) -> Result<bool> {
    Ok(attribute(path, OPAQUE)?.as_deref() == Some(b"y"))
}

pub fn is_whiteout(meta: &Metadata) -> bool {
    meta.file_type().is_char_device() && meta.rdev() == 0
}

impl<W: Write> Writer<W> {
    fn directory(&mut self, tree: &Path, relative: &Path, depth: usize) -> Result<()> {
        ensure!(depth < MAX_DEPTH, "directories are nested too deeply");
        let path = tree.join(relative);
        let mut names = fs::read_dir(&path)
            .with_context(|| format!("reading {path:?}"))?
            .map(|entry| Ok(entry?.file_name()))
            .collect::<io::Result<Vec<_>>>()?;
        names.sort_unstable();
        for name in names {
            let relative = relative.join(&name);
            let path = tree.join(&relative);
            let meta = fs::symlink_metadata(&path)?;
            self.entry(&path, &relative, &name, &meta)
                .with_context(|| format!("archiving {relative:?}"))?;
            if meta.is_dir() {
                if is_opaque(&path)? {
                    self.marker(&relative.join(".wh..wh..opq"), &meta)?;
                }
                self.directory(tree, &relative, depth + 1)?;
            }
        }
        Ok(())
    }

    fn marker(&mut self, name: &Path, meta: &Metadata) -> Result<()> {
        let mut header = tar::Header::new_ustar();
        header.set_size(0);
        header.set_entry_type(tar::EntryType::Regular);
        header.set_mode(0);
        header.set_mtime(u64::try_from(meta.mtime()).unwrap_or(0));
        self.append(header, name, None, Vec::new(), io::empty())
    }

    fn entry(&mut self, path: &Path, name: &Path, base: &OsStr, meta: &Metadata) -> Result<()> {
        if is_whiteout(meta) {
            let mut hidden = std::ffi::OsString::from(".wh.");
            hidden.push(base);
            return self.marker(&name.with_file_name(hidden), meta);
        }
        let mut header = tar::Header::new_ustar();
        header.set_size(0);
        let mut extensions = Vec::new();
        header.set_mode(meta.mode() & 0o7777);
        for (key, id, set) in [("uid", meta.uid(), true), ("gid", meta.gid(), false)] {
            let plain = if id > MAX_PLAIN_ID {
                extensions.push((key.to_owned(), id.to_string().into_bytes()));
                0
            } else {
                id
            };
            if set {
                header.set_uid(plain.into());
            } else {
                header.set_gid(plain.into());
            }
        }
        match u64::try_from(meta.mtime()) {
            Ok(time) if time < 1 << 33 => header.set_mtime(time),
            _ => {
                header.set_mtime(0);
                extensions.push(("mtime".into(), meta.mtime().to_string().into_bytes()));
            }
        }
        let kind = meta.file_type();
        if kind.is_socket() {
            return Ok(());
        }
        if meta.nlink() > 1 && !kind.is_dir() {
            let key = (meta.dev(), meta.ino());
            if let Some(first) = self.links.get(&key).cloned() {
                header.set_entry_type(tar::EntryType::Link);
                return self.append(header, name, Some(&first), extensions, io::empty());
            }
            self.links.insert(key, name.to_owned());
        }
        if kind.is_dir() {
            header.set_entry_type(tar::EntryType::Directory);
            extensions.extend(attributes(path)?);
            let mut shown = name.as_os_str().to_owned();
            shown.push("/");
            return self.append(header, Path::new(&shown), None, extensions, io::empty());
        }
        if kind.is_symlink() {
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_mode(0o777);
            let target = fs::read_link(path)?;
            return self.append(header, name, Some(&target), extensions, io::empty());
        }
        if kind.is_file() {
            header.set_entry_type(tar::EntryType::Regular);
            extensions.extend(attributes(path)?);
            let file = File::options()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(path)?;
            let size = meta.len();
            if size >= 1 << 33 {
                extensions.push(("size".into(), size.to_string().into_bytes()));
            }
            header.set_size(size);
            return self.append(header, name, None, extensions, Exact(file, size));
        }
        if kind.is_fifo() {
            header.set_entry_type(tar::EntryType::Fifo);
        } else if kind.is_char_device() || kind.is_block_device() {
            header.set_entry_type(if kind.is_char_device() {
                tar::EntryType::Char
            } else {
                tar::EntryType::Block
            });
            header.set_device_major(libc::major(meta.rdev() as _) as u32)?;
            header.set_device_minor(libc::minor(meta.rdev() as _) as u32)?;
        } else {
            bail!("unknown file type");
        }
        self.append(header, name, None, extensions, io::empty())
    }

    fn append(
        &mut self,
        mut header: tar::Header,
        name: &Path,
        link: Option<&Path>,
        mut extensions: Vec<(String, Vec<u8>)>,
        content: impl io::Read,
    ) -> Result<()> {
        let bytes = name.as_os_str().as_bytes();
        let fields = header.as_ustar_mut().context("expected a ustar header")?;
        // Non-ASCII names need no extension in practice, but the standard
        // only defines plain headers for ASCII.
        if bytes.len() > SHORT || !bytes.is_ascii() {
            extensions.push(("path".into(), bytes.to_vec()));
        }
        let length = bytes.len().min(SHORT);
        fields.name[..length].copy_from_slice(&bytes[..length]);
        if let Some(link) = link {
            let bytes = link.as_os_str().as_bytes();
            if bytes.len() > SHORT || !bytes.is_ascii() {
                extensions.push(("linkpath".into(), bytes.to_vec()));
            }
            let length = bytes.len().min(SHORT);
            fields.linkname[..length].copy_from_slice(&bytes[..length]);
        }
        if !extensions.is_empty() {
            extensions.sort_unstable();
            self.tar.append_pax_extensions(
                extensions
                    .iter()
                    .map(|(key, value)| (key.as_str(), value.as_slice())),
            )?;
        }
        header.set_cksum();
        self.tar.append(&header, content)?;
        Ok(())
    }
}

/// Fail instead of writing a damaged archive if a file has another size.
struct Exact(File, u64);

impl io::Read for Exact {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let limit = buffer
            .len()
            .min(usize::try_from(self.1).unwrap_or(usize::MAX));
        if limit == 0 {
            return Ok(0);
        }
        let count = self.0.read(&mut buffer[..limit])?;
        if count == 0 {
            return Err(io::Error::other("a file became shorter"));
        }
        self.1 -= count as u64;
        Ok(count)
    }
}

fn c_path(path: &Path) -> Result<CString> {
    Ok(CString::new(path.as_os_str().as_bytes())?)
}

fn attribute(path: &Path, name: &CStr) -> Result<Option<Vec<u8>>> {
    let path = c_path(path)?;
    let mut value = vec![0u8; 256];
    loop {
        // SAFETY: the buffer is writable for its full length.
        let length = unsafe {
            libc::lgetxattr(
                path.as_ptr(),
                name.as_ptr(),
                value.as_mut_ptr().cast(),
                value.len(),
            )
        };
        if length >= 0 {
            value.truncate(length as usize);
            return Ok(Some(value));
        }
        match io::Error::last_os_error() {
            error if error.raw_os_error() == Some(libc::ERANGE) && value.len() < 65536 => {
                value.resize(65536, 0);
            }
            error if matches!(error.raw_os_error(), Some(libc::ENODATA | libc::ENOTSUP)) => {
                return Ok(None)
            }
            error => return Err(error.into()),
        }
    }
}

fn attributes(path: &Path) -> Result<Vec<(String, Vec<u8>)>> {
    let raw = c_path(path)?;
    // Nearly every file has none, which takes one call to find out.
    // SAFETY: a null buffer of size zero only asks for the length.
    let length = unsafe { libc::llistxattr(raw.as_ptr(), std::ptr::null_mut(), 0) };
    if length <= 0 {
        return Ok(Vec::new());
    }
    let mut names = vec![0u8; length as usize];
    // SAFETY: the buffer is writable for its full length.
    let length = unsafe { libc::llistxattr(raw.as_ptr(), names.as_mut_ptr().cast(), names.len()) };
    if length < 0 {
        return Err(io::Error::last_os_error()).context("listing extended attributes");
    }
    let mut result = Vec::new();
    for name in names[..length as usize].split_inclusive(|b| *b == 0) {
        let name = CStr::from_bytes_with_nul(name)?;
        let text = name.to_str().context("invalid attribute name")?;
        let keep = text == "security.capability"
            || (text.starts_with("user.") && !text.starts_with("user.overlay."));
        if keep {
            if let Some(value) = attribute(path, name)? {
                result.push((format!("SCHILY.xattr.{text}"), value));
            }
        }
    }
    Ok(result)
}
