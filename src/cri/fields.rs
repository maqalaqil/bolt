//! Reading nested CRI requests by field number, without generated code.
use crate::api::grpc::wire::{self, Value};
use anyhow::Result;
use std::collections::BTreeMap;

/// The fields of one message. Numbers keep their raw value, everything
/// else its bytes. Repeated fields keep their order.
#[derive(Default, Debug)]
pub(super) struct Fields {
    numbers: BTreeMap<u64, Vec<u64>>,
    bytes: BTreeMap<u64, Vec<Vec<u8>>>,
}

impl Fields {
    pub(super) fn parse(input: &[u8]) -> Result<Self> {
        let mut out = Self::default();
        wire::fields(input, |number, value| {
            match value {
                Value::Number(n) => out.numbers.entry(number).or_default().push(n),
                Value::Bytes(b) => out.bytes.entry(number).or_default().push(b.to_vec()),
            }
            Ok(())
        })?;
        Ok(out)
    }

    /// Whether the message carries this field at all.
    pub(super) fn has(&self, field: u64) -> bool {
        self.numbers.contains_key(&field) || self.bytes.contains_key(&field)
    }

    pub(super) fn number(&self, field: u64) -> u64 {
        self.numbers
            .get(&field)
            .and_then(|all| all.last())
            .copied()
            .unwrap_or_default()
    }

    pub(super) fn flag(&self, field: u64) -> bool {
        self.number(field) != 0
    }

    pub(super) fn text(&self, field: u64) -> String {
        self.texts(field).pop().unwrap_or_default()
    }

    pub(super) fn texts(&self, field: u64) -> Vec<String> {
        self.bytes
            .get(&field)
            .into_iter()
            .flatten()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .collect()
    }

    /// A nested message; an absent one reads as empty.
    pub(super) fn message(&self, field: u64) -> Result<Self> {
        match self.bytes.get(&field).and_then(|all| all.last()) {
            Some(bytes) => Self::parse(bytes),
            None => Ok(Self::default()),
        }
    }

    pub(super) fn messages(&self, field: u64) -> Result<Vec<Self>> {
        self.bytes
            .get(&field)
            .into_iter()
            .flatten()
            .map(|b| Self::parse(b))
            .collect()
    }

    /// A `map<string, string>` field.
    pub(super) fn map(&self, field: u64) -> Result<BTreeMap<String, String>> {
        let mut out = BTreeMap::new();
        for entry in self.messages(field)? {
            out.insert(entry.text(1), entry.text(2));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::grpc::wire::Message;

    #[test]
    fn nested_and_repeated_fields_read_back() {
        let inner = Message::default().bytes(1, b"pod").number(4, 2);
        let message = Message::default()
            .message(1, &inner)
            .bytes(3, b"a")
            .bytes(3, b"b")
            .entry(6, "app", b"web")
            .number(9, 1);
        let frame = message.framed();
        let fields = Fields::parse(&frame[5..]).unwrap();
        let inner = fields.message(1).unwrap();
        assert_eq!((inner.text(1).as_str(), inner.number(4)), ("pod", 2));
        assert_eq!(fields.texts(3), ["a", "b"]);
        assert_eq!(fields.map(6).unwrap()["app"], "web");
        assert!(fields.flag(9) && !fields.flag(10));
        assert_eq!(fields.message(20).unwrap().text(1), "");
    }
}
