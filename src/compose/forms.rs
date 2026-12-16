//! Expand the short notations of individual Compose fields.
use super::{
    schema::{scalar, Scope},
    units,
};
use anyhow::{bail, ensure, Context, Result};
use std::net::IpAddr;
use yaml_serde::{Mapping, Value};

/// Expand one text item of a list into any number of long items.
pub(super) type Short = fn(&str, &Scope) -> Result<Vec<Mapping>>;
/// Return the long form, or None if the value already uses it.
pub(super) type Entry = fn(&Value, &Scope) -> Result<Option<Value>>;

fn record<const N: usize>(fields: [(&str, Value); N]) -> Mapping {
    fields
        .into_iter()
        .map(|(key, value)| (Value::from(key), value))
        .collect()
}

fn text_as(field: &'static str, value: &Value) -> Result<Option<Value>> {
    Ok(value
        .as_str()
        .map(|text| Value::Mapping(record([(field, text.into())]))))
}

pub(super) fn build(value: &Value, _: &Scope) -> Result<Option<Value>> {
    text_as("context", value)
}

pub(super) fn env_file(value: &Value, _: &Scope) -> Result<Option<Value>> {
    text_as("path", value)
}

pub(super) fn extends(value: &Value, _: &Scope) -> Result<Option<Value>> {
    text_as("service", value)
}

pub(super) fn include(value: &Value, _: &Scope) -> Result<Option<Value>> {
    text_as("path", value)
}

pub(super) fn dependency(_: &Value, _: &Scope) -> Result<Option<Value>> {
    Ok(Some(Value::Mapping(record([(
        "condition",
        "service_started".into(),
    )]))))
}

pub(super) fn nothing(_: &Value, _: &Scope) -> Result<Option<Value>> {
    Ok(Some(Value::Null))
}

pub(super) fn external(value: &Value, _: &Scope) -> Result<Option<Value>> {
    Ok(match value {
        Value::Bool(_) => Some(value.clone()),
        Value::String(text) => Some(
            units::boolean(text)
                .with_context(|| format!("invalid boolean {text:?}"))?
                .into(),
        ),
        _ => None,
    })
}

pub(super) fn limit(value: &Value, _: &Scope) -> Result<Option<Value>> {
    scalar(value)
        .map(|text| {
            let limit: i64 = text.parse().context("expected a whole number")?;
            Ok(limit.into())
        })
        .transpose()
}

pub(super) fn all_gpus(value: &Value, _: &Scope) -> Result<Option<Value>> {
    let Some(text) = value.as_str() else {
        return Ok(None);
    };
    ensure!(text == "all", "expected all or a list of devices");
    Ok(Some(Value::Sequence(vec![Value::Mapping(record([(
        "count",
        "all".into(),
    )]))])))
}

pub(super) fn device_count(value: &Value, _: &Scope) -> Result<Option<Value>> {
    Ok((value.as_str() == Some("all")).then(|| Value::from(-1)))
}

pub(super) fn ssh(value: &Value, _: &Scope) -> Result<Option<Value>> {
    if !value.is_mapping() {
        return Ok(None);
    }
    Ok(Some(Value::Sequence(
        pairs(value, false)?
            .into_iter()
            .map(|(key, path)| {
                let (key, path) = (key.as_str().unwrap_or_default(), path.as_str());
                match path.filter(|path| !path.is_empty()) {
                    Some(path) => format!("{key}={path}").into(),
                    None => key.into(),
                }
            })
            .collect(),
    )))
}

pub(super) fn health_test(value: &Value, _: &Scope) -> Result<Option<Value>> {
    if let Some(script) = value.as_str() {
        return Ok(Some(Value::Sequence(vec![
            "CMD-SHELL".into(),
            script.into(),
        ])));
    }
    let words = words(value)?;
    ensure!(
        words
            .first()
            .is_none_or(|mode| matches!(mode.as_str(), Some("CMD" | "CMD-SHELL" | "NONE"))),
        "a list must start with CMD, CMD-SHELL or NONE"
    );
    Ok(Some(Value::Sequence(words)))
}

fn words(value: &Value) -> Result<Vec<Value>> {
    let items = value.as_sequence().context("expected text or a list")?;
    for item in items {
        let text = item.as_str().context("expected a list of quoted text")?;
        ensure!(!text.contains('\0'), "NUL in a value");
    }
    Ok(items.clone())
}

pub(super) fn command(value: &Value, scope: &Scope) -> Result<Value> {
    let Some(text) = value.as_str() else {
        return Ok(Value::Sequence(words(value)?));
    };
    ensure!(!text.contains('\0'), "NUL in a value");
    let (words, cut) = units::words(text)?;
    if cut {
        // Docker Compose drops the rest without a message.
        scope.warn(format!(
            "only `{}` runs, because Compose stops reading a command at a shell operator. Use a list such as [sh, -c, '...'] to run the whole line",
            words.join(" ")
        ));
    }
    Ok(Value::Sequence(
        words.into_iter().map(Value::from).collect(),
    ))
}

/// Read NAME=VALUE entries or a map. A name without a value is null if
/// `unset` allows that, or empty text otherwise.
pub(super) fn pairs(value: &Value, unset: bool) -> Result<Mapping> {
    let none = || if unset { Value::Null } else { "".into() };
    let mut out = Mapping::new();
    match value {
        Value::Mapping(entries) => {
            for (key, item) in entries {
                let name = key.as_str().context("expected text as a name")?;
                ensure!(!name.is_empty(), "a name cannot be empty");
                let item = match item {
                    Value::Null => none(),
                    item => scalar(item)
                        .with_context(|| {
                            format!("{name}: expected text, a number, a boolean or nothing")
                        })?
                        .into(),
                };
                out.insert(key.clone(), item);
            }
        }
        Value::Sequence(items) => {
            for item in items {
                let text = item.as_str().context("expected NAME=VALUE text")?;
                let (name, item) = match text.split_once('=') {
                    Some((name, item)) => (name, item.into()),
                    None => (text, none()),
                };
                ensure!(
                    !name.is_empty() && !name.ends_with(char::is_whitespace),
                    "invalid name in {name:?}"
                );
                out.insert(name.into(), item);
            }
        }
        _ => bail!("expected a mapping or a list of NAME=VALUE entries"),
    }
    for (name, item) in &out {
        ensure!(
            ![name, item]
                .iter()
                .any(|v| v.as_str().is_some_and(|s| s.contains('\0'))),
            "NUL in a value"
        );
    }
    Ok(out)
}

pub(super) fn hosts(value: &Value) -> Result<Value> {
    let mut out = Vec::new();
    let mut add = |name: &str, address: &str| {
        ensure!(
            !name.is_empty() && !address.is_empty(),
            "expected HOST=ADDRESS"
        );
        let address = address
            .strip_prefix('[')
            .and_then(|a| a.strip_suffix(']'))
            .unwrap_or(address);
        let entry = Value::from(format!("{name}={address}"));
        if !out.contains(&entry) {
            out.push(entry);
        }
        Ok(())
    };
    match value {
        Value::Mapping(entries) => {
            for (name, item) in entries {
                let name = name.as_str().unwrap_or_default();
                match item {
                    Value::String(address) => add(name, address)?,
                    Value::Sequence(items) => {
                        for item in items {
                            add(name, item.as_str().context("expected an address")?)?;
                        }
                    }
                    _ => bail!("expected an address for {name}"),
                }
            }
        }
        Value::Sequence(items) => {
            for item in items {
                let text = item.as_str().context("expected HOST=ADDRESS text")?;
                let (name, address) = text
                    .split_once('=')
                    .or_else(|| text.split_once(':'))
                    .context("expected HOST=ADDRESS")?;
                add(name.trim(), address.trim())?;
            }
        }
        _ => bail!("expected a mapping or a list of HOST=ADDRESS entries"),
    }
    Ok(Value::Sequence(out))
}

pub(super) fn file_reference(text: &str, _: &Scope) -> Result<Vec<Mapping>> {
    Ok(vec![record([("source", text.into())])])
}

pub(super) fn device(text: &str, _: &Scope) -> Result<Vec<Mapping>> {
    let mut parts = text.splitn(3, ':');
    let source = parts.next().unwrap_or_default();
    ensure!(!source.is_empty(), "expected a device path");
    let target = parts.next().unwrap_or(source);
    Ok(vec![record([
        ("source", source.into()),
        ("target", target.into()),
        ("permissions", parts.next().unwrap_or("rwm").into()),
    ])])
}

/// Keep remote contexts. Resolve everything else as a local path.
pub(super) fn source(text: &str, scope: &Scope) -> Result<String> {
    let remote = text.contains("://")
        || ["git@", "github.com/", "service:", "target:"]
            .iter()
            .any(|prefix| text.starts_with(prefix));
    if remote {
        Ok(text.to_owned())
    } else {
        scope.path(text)
    }
}

/// Whether the text starts like a Windows path, such as `C:\\` or `C:/`.
pub(super) fn is_drive(text: &str) -> bool {
    matches!(text.as_bytes(), [letter, b':', b'/' | b'\\', ..] if letter.is_ascii_alphabetic())
}

pub(super) fn mount(text: &str, scope: &Scope) -> Result<Vec<Mapping>> {
    // A Windows drive letter is part of its path. `T:/dir:/target` names a
    // drive too, but `t:/target` and `t:/target:ro` mean a volume called t.
    let drive = is_drive(text)
        && (text[1..].starts_with(":\\")
            || text[3..]
                .split(':')
                .nth(1)
                .is_some_and(|s| s.starts_with('/')));
    let split = if drive { 2 } else { 0 };
    let mut parts = text[split..].split(':');
    let first = parts.next().unwrap_or_default();
    let source = &text[..split + first.len()];
    let Some(target) = parts.next() else {
        ensure!(!source.is_empty(), "expected a container path");
        return Ok(vec![record([
            ("type", "volume".into()),
            ("target", source.into()),
        ])]);
    };
    let options = parts.next().unwrap_or_default();
    ensure!(
        !source.is_empty() && !target.is_empty() && parts.next().is_none(),
        "expected SOURCE:TARGET[:OPTIONS]"
    );
    let bind = drive || source.starts_with(['.', '/', '~']);
    let mut binding = Mapping::new();
    let mut volume = Mapping::new();
    let mut read_only = false;
    for option in options.split(',').filter(|o| !o.is_empty()) {
        match option {
            "ro" => read_only = true,
            "rw" => read_only = false,
            "nocopy" => {
                volume.insert("nocopy".into(), true.into());
            }
            "z" | "Z" => {
                binding.insert("selinux".into(), option.into());
            }
            "shared" | "slave" | "private" | "rshared" | "rslave" | "rprivate" => {
                binding.insert("propagation".into(), option.into());
            }
            // These only ever affected file sharing on Docker Desktop.
            "cached" | "delegated" | "consistent" => (),
            _ => scope.warn(format!(
                "mount option {option:?} for {target} has no effect"
            )),
        }
    }
    let mut out = record([
        ("type", if bind { "bind" } else { "volume" }.into()),
        ("source", source.into()),
        ("target", target.into()),
        ("read_only", read_only.into()),
    ]);
    if bind {
        out.insert("bind".into(), Value::Mapping(binding));
    }
    if !bind || !volume.is_empty() {
        out.insert("volume".into(), Value::Mapping(volume));
    }
    Ok(vec![out])
}

fn port_range(text: &str, what: &str) -> Result<(u16, u16)> {
    let number = |text: &str| {
        text.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| text.parse::<u16>().ok())
            .flatten()
            .with_context(|| format!("invalid {what} port {text:?}"))
    };
    let (first, last) = text.split_once('-').unwrap_or((text, text));
    let range = (number(first)?, number(last)?);
    ensure!(range.0 <= range.1, "invalid {what} port range {text:?}");
    Ok(range)
}

/// Expand [HOST_IP:][HOST:]CONTAINER[/PROTOCOL], where ports can be ranges.
pub(super) fn port(text: &str, _: &Scope) -> Result<Vec<Mapping>> {
    let (address, protocol) = text.split_once('/').unwrap_or((text, "tcp"));
    let protocol = protocol.to_ascii_lowercase();
    ensure!(
        matches!(protocol.as_str(), "tcp" | "udp" | "sctp"),
        "unknown protocol {protocol:?}"
    );
    let (host, target) = match address.rsplit_once(':') {
        Some((host, target)) => (host, target),
        None => ("", address),
    };
    let (ip, published) = host.rsplit_once(':').unwrap_or(("", host));
    let ip = ip
        .strip_prefix('[')
        .and_then(|ip| ip.strip_suffix(']'))
        .unwrap_or(ip);
    ensure!(
        ip.is_empty() || ip.parse::<IpAddr>().is_ok(),
        "invalid host address {ip:?}"
    );
    let (first, last) = port_range(target, "container")?;
    ensure!(first > 0, "container port 0 is invalid");
    let host_ports = (!published.is_empty())
        .then(|| port_range(published, "host"))
        .transpose()?;
    if let Some((low, high)) = host_ports {
        ensure!(
            first == last || high - low == last - first,
            "host ports {published} and container ports {target} differ in number"
        );
    }
    Ok((first..=last)
        .map(|target| {
            let mut out = record([("mode", "ingress".into())]);
            if !ip.is_empty() {
                out.insert("host_ip".into(), ip.into());
            }
            out.insert("target".into(), target.into());
            if let Some((low, high)) = host_ports {
                let published = if first == last && low != high {
                    format!("{low}-{high}")
                } else {
                    (low + (target - first)).to_string()
                };
                out.insert("published".into(), published.into());
            }
            out.insert("protocol".into(), protocol.as_str().into());
            out
        })
        .collect())
}
