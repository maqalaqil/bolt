//! Label validation and filters for containers, images and volumes.
//! Labels never become process environment variables or runtime options.
use super::filters::{values, UniqueMap};
use anyhow::{ensure, Result};
use serde::{de, Deserialize};
use serde_json::Value;
use std::{collections::BTreeMap, rc::Rc};

const MAX_BYTES: usize = 8 * 1024;
pub(super) type Map = BTreeMap<String, String>;

fn valid_key(key: &str) -> bool {
    (1..=256).contains(&key.len()) && !key.contains('=') && !key.chars().any(char::is_control)
}

pub(crate) fn validate(map: &Map) -> Result<()> {
    ensure!(map.len() <= 64, "expected at most 64 labels");
    for (key, value) in map {
        ensure!(valid_key(key), "invalid label key");
        ensure!(!value.contains('\0'), "NUL in label value");
    }
    ensure!(
        serde_json::to_vec(map)?.len() <= MAX_BYTES,
        "labels exceed 8 KiB"
    );
    Ok(())
}

// A duplicate key in restored metadata must never change a pruning decision.
pub(crate) fn from_stored(bytes: &[u8]) -> Result<Map> {
    let UniqueMap(map) = serde_json::from_slice(bytes)?;
    validate(&map)?;
    Ok(map)
}

#[derive(Clone, Debug, Default)]
pub(super) struct Labels(Option<Rc<Map>>);

impl Labels {
    pub(super) fn parse(body: &[u8], request: &Value) -> Result<Self> {
        // Value has already collapsed duplicate keys. Only re-read a body
        // containing Labels, before stripping a CLI's empty default object.
        if request.get("Labels").is_none() {
            return Ok(Self::default());
        }
        #[derive(Deserialize)]
        struct Request {
            #[serde(rename = "Labels")]
            labels: Option<UniqueMap<String>>,
        }
        Self::from_map(serde_json::from_slice::<Request>(body)?.labels)
    }

    pub(super) fn from_map(labels: Option<UniqueMap<String>>) -> Result<Self> {
        let Some(UniqueMap(map)) = labels else {
            return Ok(Self::default());
        };
        if map.is_empty() {
            return Ok(Self::default());
        }
        validate(&map)?;
        Ok(Self(Some(Rc::new(map))))
    }

    /// Add an image's labels. They are not subject to the limits for requests.
    pub(super) fn inherit(&mut self, image: &Map) {
        if !image.is_empty() {
            let mut merged = image.clone();
            merged.extend(self.map().clone());
            self.0 = Some(Rc::new(merged));
        }
    }

    pub(super) fn map(&self) -> &Map {
        static EMPTY: Map = Map::new();
        self.0.as_deref().unwrap_or(&EMPTY)
    }
}

// Unlike the alternative names or statuses in other filters, Docker's label
// predicates must all match. "key" tests presence and "key=" tests emptiness.
#[derive(Debug, Default)]
pub(crate) struct Filter(Vec<(String, Option<String>)>);

impl<'de> Deserialize<'de> for Filter {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let mut filter = Self::default();
        for expression in values(d)? {
            filter.push(&expression).map_err(de::Error::custom)?;
        }
        Ok(filter)
    }
}

impl Filter {
    pub(crate) fn push(&mut self, expression: &str) -> Result<()> {
        let (key, value) = match expression.split_once('=') {
            Some((key, value)) => (key, Some(value.to_owned())),
            None => (expression, None),
        };
        ensure!(self.0.len() < 64, "expected at most 64 label filters");
        ensure!(
            valid_key(key) && expression.len() <= MAX_BYTES && !expression.contains('\0'),
            "invalid label filter"
        );
        self.0.push((key.to_owned(), value));
        Ok(())
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn matches(&self, labels: &Map) -> bool {
        self.matches_with(|key| labels.get(key).map(String::as_str))
    }

    pub(super) fn matches_with<'a>(&self, get: impl Fn(&str) -> Option<&'a str>) -> bool {
        self.0.iter().all(|(key, expected)| {
            get(key).is_some_and(|actual| expected.as_deref().is_none_or(|v| v == actual))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(body: &str) -> Result<Labels> {
        Labels::parse(body.as_bytes(), &serde_json::from_str(body)?)
    }

    #[test]
    fn limits_include_json_escaping_and_duplicates_cannot_hide_in_defaults() -> Result<()> {
        for body in [r#"{}"#, r#"{"Labels":{}}"#, r#"{"Labels":null}"#] {
            assert!(parse(body)?.map().is_empty());
        }
        for body in [
            r#"{"Labels":null,"Labels":{}}"#,
            r#"{"Labels":{"a":"one","\u0061":"two"}}"#,
            r#"{"Labels":[]}"#,
            r#"{"Labels":{"a":null}}"#,
            r#"{"Labels":{"a":1}}"#,
            r#"{"Labels":{"":"x"}}"#,
            r#"{"Labels":{"a=b":"x"}}"#,
            r#"{"Labels":{"a\n":"x"}}"#,
            r#"{"Labels":{"a":"\u0000"}}"#,
        ] {
            assert!(parse(body).is_err(), "{body}");
        }
        let labels = |s: &str| parse(&json!({"Labels":{"k":s}}).to_string());
        assert!(labels(&"x".repeat(MAX_BYTES - 8)).is_ok());
        assert!(labels(&"x".repeat(MAX_BYTES - 7)).is_err());
        assert!(labels(&"\n".repeat(MAX_BYTES / 2)).is_err());
        let mut pairs = (0..64)
            .map(|i| (i.to_string(), String::new()))
            .collect::<Map>();
        assert!(parse(&json!({"Labels":pairs}).to_string()).is_ok());
        pairs.insert("extra".to_string(), String::new());
        assert!(parse(&json!({"Labels":pairs}).to_string()).is_err());
        Ok(())
    }

    #[test]
    fn match_all_label_expressions_and_only_split_the_first_equals() -> Result<()> {
        let labels = parse(r#"{"Labels":{"project":"lab","flag":"","url":"x=a+b&y=2"}}"#)?;
        for (input, matches) in [
            (r#"["project","flag=","url=x=a+b&y=2"]"#, true),
            (r#"{"project=lab":true,"flag":true}"#, true),
            (r#"["project=lab","flag=x"]"#, false),
            (r#"["project=lab","project=other"]"#, false),
            (r#"["project="]"#, false),
            (r#"["missing="]"#, false),
            (r#"["Project"]"#, false),
        ] {
            let filter: Filter = serde_json::from_str(input)?;
            assert_eq!(filter.matches(labels.map()), matches, "{input}");
        }
        for raw in [
            r#"["=bad"]"#,
            r#"[""]"#,
            r#"["bad\u0000"]"#,
            r#"[]"#,
            r#"{"key":false,"key":true}"#,
            r#"{"key":true,"key":true}"#,
        ] {
            assert!(serde_json::from_str::<Filter>(raw).is_err(), "{raw}");
        }
        Ok(())
    }
}
