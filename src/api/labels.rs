//! Immutable container metadata shared by inspect, list and event history.
//! Labels never become process environment variables or runtime options.
use super::filters::{values, UniqueMap};
use anyhow::{ensure, Result};
use serde::{de, Deserialize};
use serde_json::Value;
use std::{collections::BTreeMap, rc::Rc};

const MAX_BYTES: usize = 8 * 1024;
type Map = BTreeMap<String, String>;

fn valid_key(key: &str) -> bool {
    (1..=256).contains(&key.len()) && !key.contains('=') && !key.chars().any(char::is_control)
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
        let Some(UniqueMap(map)) = serde_json::from_slice::<Request>(body)?.labels else {
            return Ok(Self::default());
        };
        if map.is_empty() {
            return Ok(Self::default());
        }
        for (key, value) in &map {
            ensure!(valid_key(key), "invalid container label key");
            ensure!(!value.contains('\0'), "NUL in container label value");
        }
        ensure!(
            serde_json::to_vec(&map)?.len() <= MAX_BYTES,
            "container labels exceed 8 KiB"
        );
        Ok(Self(Some(Rc::new(map))))
    }

    pub(super) fn map(&self) -> &Map {
        static EMPTY: Map = Map::new();
        self.0.as_deref().unwrap_or(&EMPTY)
    }
}

// Unlike the alternative names or statuses in other filters, Docker's label
// predicates must all match. "key" tests presence and "key=" tests emptiness.
#[derive(Debug, Default)]
pub(super) struct Filter(Vec<(String, Option<String>)>);

impl<'de> Deserialize<'de> for Filter {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let mut conditions = Vec::new();
        for expression in values(d)? {
            let (key, value) = match expression.split_once('=') {
                Some((key, value)) => (key, Some(value.to_owned())),
                None => (expression.as_str(), None),
            };
            if !valid_key(key) || expression.len() > MAX_BYTES || expression.contains('\0') {
                return Err(de::Error::custom("invalid label filter"));
            }
            conditions.push((key.to_owned(), value));
        }
        Ok(Self(conditions))
    }
}

impl Filter {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn matches(&self, labels: &Map) -> bool {
        self.0.iter().all(|(key, expected)| {
            labels
                .get(key)
                .is_some_and(|actual| expected.as_ref().is_none_or(|v| v == actual))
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
