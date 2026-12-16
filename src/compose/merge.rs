//! Combine two Compose files that are already in their long form. Later
//! values win, maps merge and lists grow. A few fields are replaced whole.
use yaml_serde::{Mapping, Value};

pub(super) fn merge(mut base: Mapping, over: Mapping) -> Mapping {
    mappings(&mut base, over, &mut Vec::new());
    base
}

/// Merge one service that sits outside its document.
pub(super) fn merge_service(mut base: Mapping, over: Mapping) -> Mapping {
    mappings(&mut base, over, &mut vec!["services".into(), "_".into()]);
    base
}

/// Remove the value at a path that a later file marked as reset.
pub(super) fn clear(root: &mut Mapping, path: &[String]) {
    match path {
        [] => (),
        [name] => {
            root.remove(name);
        }
        [name, rest @ ..] => {
            if let Some(inner) = root.get_mut(name).and_then(Value::as_mapping_mut) {
                clear(inner, rest);
            }
        }
    }
}

fn mappings(base: &mut Mapping, over: Mapping, at: &mut Vec<String>) {
    for (key, item) in over {
        match base.get_mut(&key) {
            None => {
                base.insert(key, item);
            }
            Some(old) => {
                at.push(key.as_str().unwrap_or_default().to_owned());
                values(old, item, at);
                at.pop();
            }
        }
    }
}

fn values(old: &mut Value, new: Value, at: &mut Vec<String>) {
    let collection = old.is_mapping() || old.is_sequence();
    if new.is_null() && collection && !is_command(at) {
        return;
    }
    if is_whole(at, old, &new) {
        *old = new;
        return;
    }
    match (old, new) {
        (Value::Mapping(old), Value::Mapping(new)) => mappings(old, new, at),
        (Value::Sequence(old), Value::Sequence(new)) => {
            for item in new {
                if !old.contains(&item) {
                    old.push(item);
                }
            }
        }
        (old, new) => *old = new,
    }
}

fn field(at: &[String]) -> Vec<&str> {
    match at {
        [section, _, rest @ ..] if section == "services" => {
            rest.iter().map(String::as_str).collect()
        }
        _ => Vec::new(),
    }
}

/// An empty command in a later file restores the image's own.
fn is_command(at: &[String]) -> bool {
    matches!(field(at)[..], ["command" | "entrypoint"])
}

fn is_whole(at: &[String], old: &Value, new: &Value) -> bool {
    match field(at)[..] {
        ["command" | "entrypoint"]
        | ["healthcheck", "test"]
        | ["ulimits", _]
        | ["build", "ulimits", _] => true,
        // Options of one logging driver mean nothing to another.
        ["logging"] => matches!(
            (old.get("driver"), new.get("driver")),
            (Some(old), Some(new)) if old != new
        ),
        _ => false,
    }
}
