//! The syntax of `--volume`, `--tmpfs` and `--mount`.
use super::{anonymous, new, tmpfs::Tmpfs, validate_name, Mount};
use anyhow::{bail, ensure, Context, Result};

/// Resolve `.`, `..` and repeated slashes by name alone, as Docker does.
pub(super) fn clean_path(path: &str) -> Result<String> {
    ensure!(
        path.starts_with('/') && !path.contains('\0'),
        "mount path {path:?} must be absolute"
    );
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => drop(parts.pop()),
            name => parts.push(name),
        }
    }
    ensure!(
        !matches!(parts.first(), None | Some(&("proc" | "sys" | "dev"))),
        "invalid or reserved mount path {path:?}"
    );
    Ok(format!("/{}", parts.join("/")))
}

pub fn parse(spec: &str) -> Result<Mount> {
    let mut parts = spec.split(':');
    let source = parts.next().unwrap();
    let Some(target) = parts.next() else {
        return anonymous(source, false);
    };
    let (mut mode, mut nocopy) = (None, false);
    for option in parts.next().into_iter().flat_map(|list| list.split(',')) {
        match option {
            "ro" | "rw" if mode.is_none() => mode = Some(option == "ro"),
            "nocopy" if !nocopy && !source.starts_with('/') => nocopy = true,
            _ => bail!("unsupported or duplicate mount option {option:?}"),
        }
    }
    ensure!(parts.next().is_none(), "unexpected mount field");
    let mount = new(source, target, mode.unwrap_or(false))?;
    Ok(if nocopy { mount.without_copy() } else { mount })
}

/// `--tmpfs PATH[:OPTIONS]`.
pub fn parse_tmpfs(spec: &str) -> Result<Mount> {
    let (target, options) = spec.split_once(':').unwrap_or((spec, ""));
    super::memory(target, Tmpfs::parse(options)?)
}

/// `--mount KEY=VALUE,...`. A key can appear once.
pub fn parse_long(spec: &str) -> Result<Mount> {
    let (mut kind, mut source, mut target) = (None, None, None);
    let (mut read_only, mut nocopy) = (None, None);
    let (mut size, mut mode) = (None, None);
    for field in spec.split(',') {
        let (key, value) = field.split_once('=').unwrap_or((field, "true"));
        let switch = match key {
            "ro" | "readonly" => Some(&mut read_only),
            "volume-nocopy" => Some(&mut nocopy),
            _ => None,
        };
        if let Some(switch) = switch {
            let value = value
                .parse::<bool>()
                .with_context(|| format!("expected {key}=true or false"))?;
            ensure!(
                switch.replace(value).is_none(),
                "duplicate mount option {key:?}"
            );
            continue;
        }
        ensure!(field.contains('='), "expected key=value in --mount");
        let slot = match key {
            "type" => &mut kind,
            "src" | "source" => &mut source,
            "dst" | "target" | "destination" => &mut target,
            "tmpfs-size" => &mut size,
            "tmpfs-mode" => &mut mode,
            _ => bail!("unsupported mount option {key:?}"),
        };
        ensure!(
            slot.replace(value).is_none(),
            "duplicate mount option {key:?}"
        );
    }
    let target = target.context("missing mount target")?;
    let read_only = read_only.unwrap_or(false);
    let kind = kind.unwrap_or("volume");
    ensure!(
        kind == "volume" || nocopy.is_none(),
        "volume-nocopy requires type=volume"
    );
    ensure!(
        kind == "tmpfs" || (size.is_none() && mode.is_none()),
        "tmpfs-size and tmpfs-mode require type=tmpfs"
    );
    let mount = match (kind, source) {
        ("bind", source) => {
            let source = source.context("missing mount source")?;
            clean_path(source)?;
            new(source, target, read_only)?
        }
        ("volume", None) => anonymous(target, read_only)?,
        ("volume", Some(name)) => {
            validate_name(name)?;
            new(name, target, read_only)?
        }
        ("tmpfs", source) => {
            ensure!(source.is_none(), "type=tmpfs has no source");
            let size = size.map(bytes).transpose()?;
            let mode = mode
                .map(|mode| u32::from_str_radix(mode, 8).context("expected an octal tmpfs-mode"))
                .transpose()?;
            super::memory(target, Tmpfs::new(read_only, size, mode)?)?
        }
        _ => bail!("expected type=bind, type=volume or type=tmpfs"),
    };
    Ok(if nocopy == Some(true) {
        mount.without_copy()
    } else {
        mount
    })
}

/// A size such as `64m` or `1GiB`, in powers of 1024 as in Docker.
fn bytes(text: &str) -> Result<u64> {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let unit = text[digits..].to_ascii_lowercase();
    let shift = match unit.trim_end_matches('b').trim_end_matches('i') {
        "" if matches!(unit.as_str(), "" | "b") => 0,
        "k" => 10,
        "m" => 20,
        "g" => 30,
        "t" => 40,
        _ => bail!("invalid size {text:?}, expected for example 64m"),
    };
    text[..digits]
        .parse::<u64>()
        .ok()
        .and_then(|value| value.checked_mul(1 << shift))
        .with_context(|| format!("invalid size {text:?}, expected for example 64m"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn mount_syntax_and_modes() -> Result<()> {
        assert_eq!(
            parse("/work dir:/src:ro")?,
            parse_long("type=bind,source=/work dir,target=/src,readonly")?
        );
        assert_eq!(
            parse("cache-1:/tmp:rw")?,
            parse_long("src=cache-1,dst=/tmp,readonly=false")?
        );
        assert_eq!(
            parse("cache:/tmp")?,
            parse_long("type=volume,src=cache,destination=/tmp")?
        );
        assert_eq!(
            parse("cache:/tmp:nocopy,ro")?,
            parse_long("src=cache,dst=/tmp,volume-nocopy,readonly")?
        );
        assert_eq!(
            parse("cache:/tmp")?,
            parse_long("src=cache,dst=/tmp,volume-nocopy=false")?
        );
        for invalid in [
            "",
            "tmp",
            "/proc/x",
            "../x:/tmp",
            "a/b:/tmp",
            "cache:/tmp:Z",
            "cache:/tmp:ro:rw",
            "cache:/tmp:ro,rw",
            "cache:/tmp:",
            "cache:/tmp:nocopy,nocopy",
            "/work:/tmp:nocopy",
            "cache:relative",
            "cache:/",
            "cache:/..",
            "cache:/data/../..",
            "cache:/data/../proc/x",
            "cache://dev/null",
            "/data/../..:/export",
            "/data/../proc/self:/data",
            "cache:/dev/null",
            "cache:/proc",
            "cache:/sys",
            "/:/export",
            "/dev/shm:/data",
            "/proc/self/fd:/data",
            "/sys:/data",
            ":/data",
        ] {
            assert!(parse(invalid).is_err(), "{invalid}");
        }
        for invalid in [
            "type=bind,src=cache,dst=/data",
            "type=volume,src=/work,target=/dest",
            "type=tmpfs,src=cache,dst=/data",
            "type=tmpfs",
            "type=tmpfs,dst=/data,volume-nocopy",
            "type=tmpfs,dst=/data,tmpfs-mode=888",
            "type=tmpfs,dst=/data,tmpfs-size=big",
            "type=npipe,src=/a,dst=/data",
            "src=cache,dst=/data,tmpfs-size=1m",
            "src=cache",
            "type=bind,target=/src",
            "src=cache,dst=/data,readonly,ro",
            "src=cache,dst=/data,src=other",
            "src=cache,dst=/data,destination=/other",
            "src=cache,dst=/data,foo=x",
            "src=cache,dst=/data,ro=invalid",
            "src=cache,dst=/data,volume-nocopy=1",
            "type=bind,src=/work,dst=/data,volume-nocopy",
        ] {
            assert!(parse_long(invalid).is_err(), "{invalid}");
        }
        Ok(())
    }

    #[test]
    fn a_target_alone_names_a_new_volume() -> Result<()> {
        let mounts = [
            parse("/data")?,
            parse("/data/")?,
            parse_long("dst=/data")?,
            parse_long("type=volume,dst=/data,ro")?,
        ];
        for (index, mount) in mounts.iter().enumerate() {
            assert!(mount.anonymous() && mount.target() == Path::new("/data"));
            assert_eq!(mount.read_only(), index == 3);
            let name = mount.volume_name().unwrap();
            assert!(name.len() == 64 && mounts[..index].iter().all(|m| m.source != name));
        }
        assert!(!parse("cache:/data")?.anonymous());
        Ok(())
    }

    #[test]
    fn paths_are_cleaned_by_name_before_any_check() -> Result<()> {
        for (written, clean) in [
            ("/a/b/../c//d/./", "/a/c/d"),
            ("/../../data", "/data"),
            ("/proc/../srv", "/srv"),
            ("/a b/...", "/a b/..."),
        ] {
            let mount = parse(&format!("{written}:{written}"))?;
            assert_eq!(mount, new(clean, clean, false)?);
            assert_eq!(mount.source(), clean);
            assert_eq!(mount.target(), Path::new(clean));
        }
        Ok(())
    }

    #[test]
    fn memory_mounts_have_options_but_no_source() -> Result<()> {
        assert_eq!(
            parse_tmpfs("/data:size=65536k,mode=0700,ro")?,
            parse_long("type=tmpfs,dst=/data/,tmpfs-size=64MiB,tmpfs-mode=700,ro")?
        );
        assert_eq!(parse_tmpfs("/data")?, parse_long("type=tmpfs,dst=/data")?);
        let mount = parse_tmpfs("/data")?;
        assert!(mount.volume_name().is_none() && mount.bind().is_none());
        for invalid in ["", "data", "/", "/proc/x", "/data:size", "/data:rw:ro"] {
            assert!(parse_tmpfs(invalid).is_err(), "{invalid}");
        }
        for (text, size) in [
            ("0", 0),
            ("12", 12),
            ("3b", 3),
            ("2K", 2048),
            ("1gib", 1 << 30),
        ] {
            assert_eq!(bytes(text)?, size);
        }
        for invalid in ["", "m", "-1", "1.5g", "1bb", "1i", "1mm", "99999999999t"] {
            assert!(bytes(invalid).is_err(), "{invalid}");
        }
        Ok(())
    }
}
