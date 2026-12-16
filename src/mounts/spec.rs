//! The syntax of `--volume`, `--tmpfs` and `--mount`.
use super::{anonymous, new, tmpfs::Tmpfs, validate_name, BindOptions, Mount};
use anyhow::{bail, ensure, Context, Result};
use std::{collections::BTreeMap, path::Path};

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

/// `--volume` of the command line, where a source may be relative.
pub fn parse_cli(spec: &str) -> Result<Mount> {
    match spec.split_once(':') {
        Some((source, rest)) if relative(source) => parse(&format!("{}:{rest}", absolute(source)?)),
        _ => parse(spec),
    }
}

fn relative(source: &str) -> bool {
    matches!(source, "." | "..") || source.starts_with("./") || source.starts_with("../")
}

fn absolute(source: &str) -> Result<String> {
    let folder = std::env::current_dir().context("finding the current directory")?;
    let folder = folder.to_str().context("expected a UTF-8 directory name")?;
    ensure!(
        !folder.contains(':'),
        "use --mount in a directory with a colon in its name"
    );
    Ok(format!("{folder}/{source}"))
}

/// `SOURCE:/target[:OPTIONS]`, or a target alone.
pub fn parse(spec: &str) -> Result<Mount> {
    let mut parts = spec.split(':');
    let source = parts.next().unwrap();
    let Some(target) = parts.next() else {
        return anonymous(source, false);
    };
    let bind = source.starts_with('/');
    let (mut mode, mut nocopy, mut propagation, mut other) = (None, None, None, Vec::new());
    for option in parts.next().into_iter().flat_map(|list| list.split(',')) {
        let repeated = match option {
            "ro" | "rw" => mode.replace(option).is_some(),
            "nocopy" if !bind => nocopy.replace(option).is_some(),
            "private" | "rprivate" | "slave" | "rslave" | "shared" | "rshared" if bind => {
                propagation.replace(option).is_some()
            }
            "z" | "Z" | "cached" | "delegated" | "consistent" => {
                without_effect(option)?;
                other.contains(&option) || {
                    other.push(option);
                    false
                }
            }
            _ => bail!("unsupported mount option {option:?}"),
        };
        ensure!(!repeated, "duplicate mount option {option:?}");
    }
    ensure!(parts.next().is_none(), "unexpected mount field");
    let mut mount = new(source, target, mode == Some("ro"))?;
    if bind {
        let mut options = BindOptions {
            create: true,
            ..BindOptions::default()
        };
        options.propagation(propagation.unwrap_or_default())?;
        mount = mount.with_bind(options);
    }
    Ok(if nocopy.is_some() {
        mount.without_copy()
    } else {
        mount
    })
}

/// Docker accepts these everywhere, but on Linux without SELinux they change
/// nothing.
pub(crate) fn without_effect(option: &str) -> Result<()> {
    match option {
        "z" | "Z" => ensure!(
            !Path::new("/sys/fs/selinux/enforce").exists(),
            "Bolt cannot relabel files for SELinux, see option {option:?}"
        ),
        "" | "default" | "cached" | "delegated" | "consistent" => {}
        _ => bail!("unsupported mount option {option:?}"),
    }
    Ok(())
}

/// `--tmpfs PATH[:OPTIONS]`.
pub fn parse_tmpfs(spec: &str) -> Result<Mount> {
    let (target, options) = spec.split_once(':').unwrap_or((spec, ""));
    super::memory(target, Tmpfs::parse(options)?)
}

/// `--mount KEY=VALUE,...`. A key can appear once, except for labels.
pub fn parse_long(spec: &str) -> Result<Mount> {
    let mut fields = Fields::read(spec)?;
    let target = fields.take("target").context("missing mount target")?;
    let read_only = fields.switch("readonly")?;
    let kind = fields.take("type").unwrap_or("volume");
    let source = fields.take("source");
    without_effect(fields.take("consistency").unwrap_or_default())?;
    let mount = match (kind, source) {
        ("bind", source) => {
            let source = source.context("missing mount source")?;
            let source = if relative(source) {
                absolute(source)?
            } else {
                source.to_owned()
            };
            clean_path(&source)?;
            let mut options = BindOptions::default();
            options.propagation(fields.take("bind-propagation").unwrap_or_default())?;
            let recursion = fields.take("bind-recursive").unwrap_or("enabled");
            options.recursion(recursion, read_only)?;
            new(&source, target, read_only)?.with_bind(options)
        }
        ("volume", source) => {
            let mut mount = match source {
                None => anonymous(target, read_only)?,
                Some(name) => {
                    validate_name(name)?;
                    new(name, target, read_only)?
                }
            };
            if fields.switch("volume-nocopy")? {
                mount = mount.without_copy();
            }
            if let Some(path) = fields.take("volume-subpath") {
                mount = mount.with_subpath(path)?;
            }
            let driver = fields.take("volume-driver").unwrap_or("local");
            ensure!(driver == "local", "only local volumes are supported");
            mount
                .with_labels(std::mem::take(&mut fields.labels))?
                .with_options(std::mem::take(&mut fields.options))?
        }
        ("tmpfs", source) => {
            ensure!(source.is_none(), "type=tmpfs has no source");
            let size = fields.take("tmpfs-size").map(bytes).transpose()?;
            let mode = fields
                .take("tmpfs-mode")
                .map(|mode| u32::from_str_radix(mode, 8).context("expected an octal tmpfs-mode"))
                .transpose()?;
            super::memory(target, Tmpfs::new(read_only, size, mode)?)?
        }
        _ => bail!("expected type=bind, type=volume or type=tmpfs"),
    };
    fields.finish(kind)?;
    Ok(mount)
}

/// Split at commas, except within a field in double quotes, as Docker does.
fn split(spec: &str) -> Result<Vec<&str>> {
    let (mut fields, mut rest) = (Vec::new(), Some(spec));
    while let Some(text) = rest {
        let (field, after) = match text.strip_prefix('"') {
            Some(quoted) => {
                let (field, after) = quoted
                    .split_once('"')
                    .context("missing closing quote in --mount")?;
                ensure!(
                    after.is_empty() || after.starts_with(','),
                    "unexpected text after a quoted field in --mount"
                );
                (field, after.strip_prefix(','))
            }
            None => match text.split_once(',') {
                Some((field, after)) => (field, Some(after)),
                None => (text, None),
            },
        };
        fields.push(field);
        rest = after;
    }
    Ok(fields)
}

/// The fields that no one has used yet, under their usual names.
struct Fields<'a> {
    values: BTreeMap<&'a str, &'a str>,
    labels: BTreeMap<String, String>,
    options: BTreeMap<String, String>,
}

impl<'a> Fields<'a> {
    fn read(spec: &'a str) -> Result<Self> {
        let (mut values, mut labels) = (BTreeMap::new(), BTreeMap::new());
        let mut options = BTreeMap::new();
        for field in split(spec)? {
            let (key, value) = match field.split_once('=') {
                Some(pair) => pair,
                None if matches!(field, "ro" | "readonly" | "volume-nocopy") => (field, "true"),
                None => bail!("expected key=value in --mount, not {field:?}"),
            };
            let key = match key {
                "src" => "source",
                "dst" | "destination" => "target",
                "ro" => "readonly",
                key => key,
            };
            let pairs = match key {
                "volume-label" => Some(&mut labels),
                "volume-opt" => Some(&mut options),
                _ => None,
            };
            let repeated = if let Some(pairs) = pairs {
                let (name, value) = value.split_once('=').unwrap_or((value, ""));
                pairs.insert(name.to_owned(), value.to_owned()).is_some()
            } else {
                values.insert(key, value).is_some()
            };
            ensure!(!repeated, "duplicate mount option {key:?}");
        }
        Ok(Self {
            values,
            labels,
            options,
        })
    }

    fn take(&mut self, key: &str) -> Option<&'a str> {
        self.values.remove(key)
    }

    fn switch(&mut self, key: &str) -> Result<bool> {
        self.take(key).map_or(Ok(false), |value| {
            value
                .parse()
                .with_context(|| format!("expected {key}=true or false"))
        })
    }

    fn finish(self, kind: &str) -> Result<()> {
        let key = self.values.keys().next().copied();
        let key = key.or((!self.labels.is_empty()).then_some("volume-label"));
        let key = key.or((!self.options.is_empty()).then_some("volume-opt"));
        match key {
            Some(key) => bail!("unsupported mount option {key:?} with type={kind}"),
            None => Ok(()),
        }
    }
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
    use crate::mounts::bind::Inner;

    #[test]
    fn quoted_fields_can_contain_commas() -> Result<()> {
        let mount = parse_long(r#"type=bind,"src=/a,b",dst=/c,ro"#)?;
        assert_eq!(mount.source(), "/a,b");
        assert_eq!(mount.target(), Path::new("/c"));
        assert!(mount.read_only());
        for bad in [
            r#"type=bind,"src=/a,dst=/c"#,
            r#"type=bind,"src=/a"b,dst=/c"#,
            r#"type=bind,"src=/a""b",dst=/c"#,
            "type=bind,src=/a,dst=/c,",
            "type=bind,src=/a,b,dst=/c",
        ] {
            assert!(parse_long(bad).is_err(), "{bad}");
        }
        Ok(())
    }

    #[test]
    fn mount_syntax_and_modes() -> Result<()> {
        // Only the short form creates a missing directory, as in Docker.
        let long = parse_long("type=bind,source=/work dir,target=/src,readonly")?;
        assert!(!long.creates_source());
        assert_eq!(
            parse("/work dir:/src:ro")?,
            long.with_bind(BindOptions {
                create: true,
                ..BindOptions::default()
            })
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
            "cache:/tmp:rslave",
            "/work:/tmp:rshared",
            "/work:/tmp:slave,private",
            "/work:/tmp:z,z",
            "./work:/tmp",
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
            "src=cache,dst=/data,volume-label=a,volume-label=a=b",
            "src=cache,dst=/data,volume-driver=nfs",
            "src=cache,dst=/data,volume-subpath=../x",
            "src=cache,dst=/data,volume-subpath=/x",
            "src=cache,dst=/data,volume-subpath=",
            "src=cache,dst=/data,bind-propagation=rslave",
            "type=bind,src=/a,dst=/data,volume-subpath=x",
            "type=bind,src=/a,dst=/data,volume-label=x",
            "type=bind,src=/a,dst=/data,bind-propagation=rshared",
            "type=bind,src=/a,dst=/data,bind-propagation=up",
            "type=bind,src=/a,dst=/data,bind-recursive=readonly",
            "type=bind,src=/a,dst=/data,bind-recursive=maybe",
            "type=bind,src=/a,dst=/data,bind-nonrecursive",
            "type=bind,src=/a,dst=/data,consistency=odd",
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
            // `--volume` makes a missing source, as Docker does.
            let bind = BindOptions {
                create: true,
                ..BindOptions::default()
            };
            assert_eq!(mount, new(clean, clean, false)?.with_bind(bind));
            assert_eq!(mount.source(), clean);
            assert_eq!(mount.target(), Path::new(clean));
        }
        Ok(())
    }

    #[test]
    fn bind_and_volume_options_of_both_forms() -> Result<()> {
        let bind = |spec: &str| parse_long(spec).map(|m| m.bind);
        assert!(parse("/a:/b:ro,z,rslave,cached")?.follows_host());
        assert!(!parse("/a:/b:private,delegated")?.follows_host());
        parse("cache:/b:Z,nocopy")?;
        assert_eq!(
            bind("type=bind,src=/a,dst=/b,bind-propagation=slave,consistency=cached")?,
            BindOptions {
                slave: true,
                ..BindOptions::default()
            }
        );
        for (value, inner) in [
            ("enabled", Inner::Follow),
            ("disabled", Inner::Skip),
            ("writable,ro", Inner::Writable),
            ("readonly,ro", Inner::Follow),
        ] {
            let spec = format!("type=bind,src=/a,dst=/b,bind-recursive={value}");
            assert_eq!(bind(&spec)?.inner, inner, "{value}");
        }
        let mount = parse_long("src=v,dst=/b,volume-subpath=a/b,volume-label=x=1,volume-label=y")?;
        assert_eq!(mount.subpath.as_deref(), Some(Path::new("a/b")));
        assert_eq!(mount.labels.len(), 2);
        let folder = std::env::current_dir()?;
        for (written, source) in [("./x/../y", folder.join("y")), (".", folder.clone())] {
            let long = parse_long(&format!("type=bind,src={written},dst=/b"))?;
            assert_eq!(long.bind(), Some(source.as_path()));
            let short = parse_cli(&format!("{written}:/b:ro"))?;
            assert!(short.bind() == Some(source.as_path()) && short.read_only());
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
