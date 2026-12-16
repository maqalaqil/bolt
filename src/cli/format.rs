//! The common part of Docker's `--format`: `json`, and text with
//! `{{.Field.Name}}` or `{{json .Field}}`. Other template functions are
//! errors, so a script never continues with a wrong value.
use anyhow::{bail, Context, Result};
use serde_json::Value;

#[derive(Debug)]
pub(crate) enum Format {
    Pretty,
    Json,
    Template(Vec<Part>),
}

#[derive(Debug)]
pub(crate) enum Part {
    Text(String),
    Field { path: Vec<String>, json: bool },
}

impl Format {
    pub(crate) fn parse(text: Option<&str>) -> Result<Self> {
        let text = match text {
            None => return Ok(Self::Pretty),
            Some("json") => return Ok(Self::Json),
            Some(text) => text,
        };
        let mut parts = Vec::new();
        let mut rest = text;
        while let Some((before, after)) = rest.split_once("{{") {
            let (action, after) = after.split_once("}}").context("expected }} in --format")?;
            if !before.is_empty() {
                parts.push(Part::Text(unescape(before)));
            }
            parts.push(field(action)?);
            rest = after;
        }
        if !rest.is_empty() {
            parts.push(Part::Text(unescape(rest)));
        }
        Ok(Self::Template(parts))
    }

    pub(crate) fn render(&self, value: &Value) -> Result<String> {
        match self {
            Self::Pretty => Ok(serde_json::to_string_pretty(value)?),
            Self::Json => Ok(value.to_string()),
            Self::Template(parts) => parts
                .iter()
                .map(|part| match part {
                    Part::Text(text) => Ok(text.clone()),
                    Part::Field { path, json } => {
                        let found = path.iter().try_fold(value, |value, key| {
                            value
                                .get(key)
                                .with_context(|| format!("no field .{}", path.join(".")))
                        })?;
                        Ok(if *json {
                            found.to_string()
                        } else {
                            plain(found)
                        })
                    }
                })
                .collect(),
        }
    }
}

/// Text without quotes. Objects and arrays stay JSON.
pub(crate) fn plain(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

fn unescape(text: &str) -> String {
    text.replace("\\t", "\t").replace("\\n", "\n")
}

fn field(action: &str) -> Result<Part> {
    let action = action.trim();
    let (json, path) = match action.strip_prefix("json ") {
        Some(path) => (true, path.trim()),
        None => (false, action),
    };
    let valid = path.strip_prefix('.').filter(|path| {
        path.is_empty()
            || path.split('.').all(|key| {
                !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            })
    });
    let Some(path) = valid else {
        bail!(
            "unsupported --format action {{{{{action}}}}}. Use json, {{{{.Field.Name}}}} or \
             {{{{json .Field}}}}"
        );
    };
    let path = path
        .split('.')
        .filter(|key| !key.is_empty())
        .map(str::to_owned)
        .collect();
    Ok(Part::Field { path, json })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn renders_fields_text_and_json() {
        let value = json!({"State": {"Running": true, "Pid": 7}, "Name": "/web", "Ports": ["a"]});
        for (format, expected) in [
            ("{{.Name}}", "/web"),
            ("{{ .State.Pid }}\\t{{.State.Running}}!", "7\ttrue!"),
            ("{{json .Name}}", "\"/web\""),
            ("{{json .Ports}}", "[\"a\"]"),
            ("plain", "plain"),
        ] {
            let parsed = Format::parse(Some(format)).unwrap();
            assert_eq!(parsed.render(&value).unwrap(), expected, "{format}");
        }
        let all = Format::parse(Some("{{json .}}")).unwrap();
        assert_eq!(all.render(&value).unwrap(), value.to_string());
    }

    #[test]
    fn rejects_unknown_fields_and_functions() {
        let value = json!({"Name": "web"});
        let missing = Format::parse(Some("{{.State.Pid}}")).unwrap();
        assert!(missing.render(&value).is_err());
        for bad in [
            "{{range .Ports}}x{{end}}",
            "{{.Name",
            "{{upper .Name}}",
            "{{..Name}}",
            "{{}}",
        ] {
            assert!(Format::parse(Some(bad)).is_err(), "{bad}");
        }
    }
}
