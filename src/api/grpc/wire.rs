//! The small part of protobuf and gRPC framing that a build needs.
use anyhow::{bail, ensure, Context, Result};
use bytes::{Buf, Bytes, BytesMut};
use h2::{RecvStream, SendStream};
use std::{collections::BTreeMap, future::poll_fn};

/// Larger messages are refused before they are received.
const MAX_MESSAGE: usize = 16 << 20;

pub enum Value<'a> {
    Number(u64),
    Bytes(&'a [u8]),
}

impl<'a> Value<'a> {
    pub fn bytes(&self) -> Result<&'a [u8]> {
        match self {
            Self::Bytes(bytes) => Ok(bytes),
            Self::Number(_) => bail!("invalid field in a gRPC message"),
        }
    }

    pub fn text(&self) -> Result<String> {
        String::from_utf8(self.bytes()?.to_vec()).context("invalid text in a gRPC message")
    }

    pub fn number(&self) -> Result<u64> {
        match self {
            Self::Number(number) => Ok(*number),
            Self::Bytes(_) => bail!("invalid field in a gRPC message"),
        }
    }
}

fn varint(input: &mut &[u8]) -> Result<u64> {
    let mut number = 0;
    for shift in (0..64).step_by(7) {
        let (byte, rest) = input.split_first().context("short gRPC message")?;
        *input = rest;
        number |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(number);
        }
    }
    bail!("invalid number in a gRPC message")
}

fn take<'a>(input: &mut &'a [u8], size: usize) -> Result<&'a [u8]> {
    let (part, rest) = input.split_at_checked(size).context("short gRPC message")?;
    *input = rest;
    Ok(part)
}

/// Call `each` for every field, in order.
pub fn fields<'a>(
    mut input: &'a [u8],
    mut each: impl FnMut(u64, Value<'a>) -> Result<()>,
) -> Result<()> {
    while !input.is_empty() {
        let tag = varint(&mut input)?;
        let value = match tag & 7 {
            0 => Value::Number(varint(&mut input)?),
            1 => Value::Bytes(take(&mut input, 8)?),
            2 => {
                let size = usize::try_from(varint(&mut input)?)?;
                Value::Bytes(take(&mut input, size)?)
            }
            5 => Value::Bytes(take(&mut input, 4)?),
            _ => bail!("invalid field in a gRPC message"),
        };
        each(tag >> 3, value)?;
    }
    Ok(())
}

/// One entry of a map with text keys and values.
pub fn entry(input: &[u8], map: &mut BTreeMap<String, String>) -> Result<()> {
    let (mut key, mut text) = (String::new(), String::new());
    fields(input, |number, value| {
        match number {
            1 => key = value.text()?,
            2 => text = value.text()?,
            _ => {}
        }
        Ok(())
    })?;
    map.insert(key, text);
    Ok(())
}

/// A message under construction. Default values are left out, as protobuf does.
#[derive(Default, Clone)]
pub struct Message(Vec<u8>);

impl Message {
    fn varint(&mut self, mut number: u64) {
        while number >= 0x80 {
            self.0.push(number as u8 | 0x80);
            number >>= 7;
        }
        self.0.push(number as u8);
    }

    pub fn number(mut self, field: u64, number: u64) -> Self {
        if number != 0 {
            self.varint(field << 3);
            self.varint(number);
        }
        self
    }

    fn put(mut self, field: u64, bytes: &[u8]) -> Self {
        self.varint(field << 3 | 2);
        self.varint(bytes.len() as u64);
        self.0.extend_from_slice(bytes);
        self
    }

    pub fn bytes(self, field: u64, bytes: &[u8]) -> Self {
        if bytes.is_empty() {
            return self;
        }
        self.put(field, bytes)
    }

    pub fn message(self, field: u64, message: &Self) -> Self {
        self.put(field, &message.0)
    }

    pub fn entry(self, field: u64, key: &str, value: &[u8]) -> Self {
        let entry = Self::default().bytes(1, key.as_bytes()).bytes(2, value);
        self.message(field, &entry)
    }

    pub fn framed(&self) -> Bytes {
        let mut frame = Vec::with_capacity(self.0.len() + 5);
        frame.push(0);
        frame.extend((self.0.len() as u32).to_be_bytes());
        frame.extend_from_slice(&self.0);
        frame.into()
    }
}

/// The messages of one direction of a call.
pub struct Incoming {
    stream: RecvStream,
    buffer: BytesMut,
}

impl Incoming {
    pub fn new(stream: RecvStream) -> Self {
        Self {
            stream,
            buffer: BytesMut::new(),
        }
    }

    pub async fn next(&mut self) -> Result<Option<Bytes>> {
        loop {
            if let Some((head, _)) = self.buffer.split_first_chunk::<5>() {
                ensure!(head[0] == 0, "compressed gRPC messages are not supported");
                let size = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
                ensure!(size <= MAX_MESSAGE, "oversized gRPC message");
                if self.buffer.len() >= size + 5 {
                    self.buffer.advance(5);
                    return Ok(Some(self.buffer.split_to(size).freeze()));
                }
            }
            let Some(data) = self.stream.data().await else {
                ensure!(self.buffer.is_empty(), "short gRPC message");
                return Ok(None);
            };
            let data = data?;
            self.stream.flow_control().release_capacity(data.len())?;
            self.buffer.extend_from_slice(&data);
        }
    }

    pub async fn trailers(&mut self) -> Result<Option<http::HeaderMap>> {
        Ok(self.stream.trailers().await?)
    }
}

/// Send a message at the speed of its reader.
pub async fn send(stream: &mut SendStream<Bytes>, message: &Message) -> Result<()> {
    let mut frame = message.framed();
    while !frame.is_empty() {
        stream.reserve_capacity(frame.len());
        let room = poll_fn(|context| stream.poll_capacity(context))
            .await
            .context("the client has gone away")??;
        let part = frame.split_to(room.min(frame.len()));
        stream.send_data(part, false)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_survive_a_round_trip() {
        let inner = Message::default().number(2, 300);
        let message = Message::default()
            .number(1, 0)
            .bytes(3, b"text")
            .entry(4, "key", b"value")
            .message(5, &inner)
            .message(6, &Message::default());
        let frame = message.framed();
        assert_eq!(frame[..5], [0, 0, 0, 0, frame.len() as u8 - 5]);
        let mut seen = Vec::new();
        fields(&frame[5..], |number, value| {
            match number {
                3 => assert_eq!(value.text()?, "text"),
                4 => {
                    let mut map = BTreeMap::new();
                    entry(value.bytes()?, &mut map)?;
                    assert_eq!(map["key"], "value");
                }
                5 => fields(value.bytes()?, |number, value| {
                    assert_eq!((number, value.number()?), (2, 300));
                    Ok(())
                })?,
                _ => assert!(value.bytes()?.is_empty()),
            }
            seen.push(number);
            Ok(())
        })
        .unwrap();
        assert_eq!(seen, [3, 4, 5, 6]);
    }

    #[test]
    fn broken_messages_are_errors() {
        for bad in [&[0x0a][..], &[0x0a, 5, 1], &[0x0b], &[0xff; 11], &[0x09, 1]] {
            assert!(fields(bad, |_, _| Ok(())).is_err(), "{bad:?}");
        }
    }
}
