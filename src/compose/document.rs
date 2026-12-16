//! Decode one Compose document: YAML merge keys, then variables. Everything
//! after this step works on plain values.
use super::template::{expand, Lookup, Missing};
use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use std::{fs::File, io::Read, path::Path, sync::OnceLock};
use yaml_serde::{Mapping, Value};

const MAX_FILE: u64 = 1 << 20;
// Aliases and merge keys can repeat a block many times.
const MAX_NODES: usize = 1 << 20;

/// One YAML document, without its `!reset` and `!override` marks.
#[derive(Debug)]
pub(super) struct Layer {
    pub value: Value,
    /// Paths whose earlier value must go before this document is merged.
    pub cleared: Vec<Vec<String>>,
}

pub(super) fn read(path: &Path) -> Result<Vec<Layer>> {
    // A command can load the project twice, but standard input ends once.
    static STDIN: OnceLock<String> = OnceLock::new();
    if path != Path::new("-") {
        let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        return parse(&text(file, path)?).with_context(|| format!("reading {}", path.display()));
    }
    let input = match STDIN.get() {
        Some(input) => input,
        None => {
            let input = text(std::io::stdin(), path)?;
            STDIN.get_or_init(|| input)
        }
    };
    parse(input).context("reading standard input")
}

fn text(input: impl Read, path: &Path) -> Result<String> {
    let mut text = String::new();
    input
        .take(MAX_FILE + 1)
        .read_to_string(&mut text)
        .with_context(|| format!("reading {}", path.display()))?;
    ensure!(
        text.len() as u64 <= MAX_FILE,
        "{} exceeds 1 MiB",
        path.display()
    );
    Ok(text)
}

pub(super) fn parse(text: &str) -> Result<Vec<Layer>> {
    let mut documents = Vec::new();
    let mut nodes = 0;
    for document in yaml_serde::Deserializer::from_str(text) {
        // Going through Value reports duplicate mapping keys as errors.
        let value = Value::deserialize(document).context("invalid Compose YAML")?;
        if !value.is_null() {
            let mut value = merge_keys(value, &mut nodes)?;
            let mut cleared = Vec::new();
            take_marks(&mut value, &mut Vec::new(), &mut cleared);
            documents.push(Layer { value, cleared });
        }
    }
    ensure!(!documents.is_empty(), "the Compose file is empty");
    Ok(documents)
}

/// Apply `<<` recursively. Explicit keys win, then the first merged mapping.
fn merge_keys(value: Value, nodes: &mut usize) -> Result<Value> {
    *nodes += 1;
    ensure!(
        *nodes <= MAX_NODES,
        "the Compose file expands to too many values"
    );
    Ok(match value {
        Value::Sequence(items) => Value::Sequence(
            items
                .into_iter()
                .map(|item| merge_keys(item, nodes))
                .collect::<Result<_>>()?,
        ),
        Value::Mapping(mapping) => {
            let mut merged = Vec::new();
            let mut out = Mapping::new();
            for (key, item) in mapping {
                let Value::String(name) = &key else {
                    bail!("expected text as a mapping key. Quote numbers and booleans")
                };
                let is_merge = name == "<<";
                let item = merge_keys(item, nodes)?;
                match (is_merge, item) {
                    (false, item) => {
                        out.insert(key, item);
                    }
                    (true, Value::Sequence(items)) => merged.extend(items),
                    (true, item) => merged.push(item),
                }
            }
            for item in merged {
                let Value::Mapping(item) = item else {
                    bail!("a << merge key expects a mapping or a list of mappings")
                };
                for (key, value) in item {
                    out.entry(key).or_insert(value);
                }
            }
            Value::Mapping(out)
        }
        Value::Tagged(mut tagged) => {
            ensure!(
                tagged.tag == "!reset" || tagged.tag == "!override",
                "unsupported YAML tag {}",
                tagged.tag
            );
            tagged.value = merge_keys(tagged.value, nodes)?;
            Value::Tagged(tagged)
        }
        scalar => scalar,
    })
}

/// Record marked paths. Drop reset values and unwrap overriding ones. Returns
/// whether the value stays in the document.
fn take_marks(value: &mut Value, at: &mut Vec<String>, cleared: &mut Vec<Vec<String>>) -> bool {
    if let Value::Tagged(tagged) = value {
        cleared.push(at.clone());
        if tagged.tag == "!reset" {
            return false;
        }
        *value = std::mem::take(&mut tagged.value);
    }
    match value {
        Value::Mapping(entries) => entries.retain(|key, item| {
            at.push(key.as_str().unwrap_or_default().to_owned());
            let keep = take_marks(item, at, cleared);
            at.pop();
            keep
        }),
        // List items have no address in an earlier file.
        Value::Sequence(items) => {
            items.retain_mut(|item| take_marks(item, &mut Vec::new(), &mut Vec::new()))
        }
        _ => (),
    }
    true
}

/// Substitute variables in values. Mapping keys are literal.
pub(super) fn interpolate(
    value: Value,
    at: &str,
    lookup: Lookup,
    missing: &Missing,
) -> Result<Value> {
    Ok(match value {
        Value::String(text) => {
            Value::String(expand(&text, lookup, missing).with_context(|| at.to_owned())?)
        }
        Value::Sequence(items) => Value::Sequence(
            items
                .into_iter()
                .enumerate()
                .map(|(i, item)| interpolate(item, &format!("{at}[{i}]"), lookup, missing))
                .collect::<Result<_>>()?,
        ),
        Value::Mapping(mapping) => Value::Mapping(
            mapping
                .into_iter()
                .map(|(key, item)| {
                    let name = key.as_str().unwrap_or_default();
                    let at = if at.is_empty() {
                        name.to_owned()
                    } else {
                        format!("{at}.{name}")
                    };
                    Ok((key, interpolate(item, &at, lookup, missing)?))
                })
                .collect::<Result<_>>()?,
        ),
        other => other,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(text: &str) -> Result<Value> {
        Ok(parse(text)?.remove(0).value)
    }

    #[test]
    fn merge_keys_nest_and_keep_explicit_values() {
        let value = one(
            "a: &a {image: i, user: one}\nb: &b {<<: *a, tty: true}\nc: {<<: [*b, {tty: false, init: true}], user: two}",
        )
        .unwrap();
        assert_eq!(
            value["c"],
            one("{user: two, image: i, tty: true, init: true}").unwrap()
        );
        for bad in [
            "a: {<<: 5}",
            "a: {<<: [1]}",
            "a: {b: 1, b: 2}",
            "a: !vault x",
            "1: {}",
            "a: &a [*a]",
            "",
            "# nothing",
            "a: [",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn marks_leave_the_document_and_name_their_paths() {
        let layer = parse(
            "a: !reset {x: 1}\nb: {c: !override {d: !reset 1, e: 2}}\nf: [1, !reset 2]\ng: !reset\n",
        )
        .unwrap()
        .remove(0);
        assert_eq!(layer.value, one("{b: {c: {e: 2}}, f: [1]}").unwrap());
        assert_eq!(
            layer.cleared,
            [vec!["a"], vec!["b", "c"], vec!["b", "c", "d"], vec!["g"]]
        );
    }

    #[test]
    fn alias_expansion_is_bounded() {
        let mut text = String::from("a0: &a0 [x, x, x, x, x, x, x, x, x, x]\n");
        for i in 1..12 {
            let alias = format!("*a{}", i - 1);
            text += &format!("a{i}: &a{i} [{}]\n", [alias.as_str(); 10].join(", "));
        }
        assert!(parse(&text).is_err());
    }

    #[test]
    fn interpolation_names_the_field_and_skips_keys() {
        let value = one("services: {web: {command: ['$X', 5], labels: {$X: '$X'}}}").unwrap();
        let missing = Missing::default();
        let get = |_: &str| Some("v".to_owned());
        let out = interpolate(value, "", &get, &missing).unwrap();
        assert_eq!(
            out,
            one("services: {web: {command: [v, 5], labels: {$X: v}}}").unwrap()
        );
        let bad = one("services: {web: {command: [a, '${X']}}").unwrap();
        let error = interpolate(bad, "", &get, &missing).unwrap_err();
        assert_eq!(error.to_string(), "services.web.command[1]");
    }
}
