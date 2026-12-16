//! Feed damaged and hostile input to the parsers that strangers can reach. A
//! release build aborts on a panic, so one bad request would stop the server.
//!
//! The runs are repeatable: CI uses one seed and few rounds. Search longer
//! with `BOLT_FUZZ_ROUNDS=200000 BOLT_FUZZ_SEED=7 cargo test --release fuzz`.
//! Inputs are mutated at random, without guidance by code coverage.
mod archive;
mod compose;
mod request;

use serde_json::Value;
use std::{
    env,
    panic::{catch_unwind, AssertUnwindSafe},
};

/// A small generator (xorshift64*), so that a seed always means one sequence.
pub(crate) struct Random(u64);

impl Random {
    fn new(seed: u64) -> Self {
        // Zero would repeat forever.
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, limit: usize) -> usize {
        (self.next() >> 33) as usize % limit.max(1)
    }

    fn chance(&mut self, one_in: usize) -> bool {
        self.below(one_in) == 0
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

fn setting(name: &str, default: u64) -> u64 {
    match env::var(name) {
        Ok(text) => text.parse().expect("expected a number"),
        Err(_) => default,
    }
}

/// Run `target` with a new input each round and name the input that fails.
fn run<I: std::fmt::Debug>(
    rounds: u64,
    mut input: impl FnMut(&mut Random) -> I,
    mut target: impl FnMut(&I),
) {
    let seed = setting("BOLT_FUZZ_SEED", 1);
    for round in 0..setting("BOLT_FUZZ_ROUNDS", rounds) {
        let mut random = Random::new(seed.wrapping_add(round));
        let input = input(&mut random);
        if catch_unwind(AssertUnwindSafe(|| target(&input))).is_err() {
            panic!(
                "repeat with BOLT_FUZZ_SEED={} BOLT_FUZZ_ROUNDS=1: {input:?}",
                { seed.wrapping_add(round) }
            );
        }
    }
}

/// Inputs that all fail at the first step would prove nothing. A repeated
/// single failure is exempt.
fn reached(count: u64, what: &str) {
    eprintln!("{count} {what}");
    assert!(count > 0 || env::var_os("BOLT_FUZZ_ROUNDS").is_some());
}

const TEXTS: [&str; 24] = [
    "",
    "/",
    ".",
    "..",
    "../x",
    "a/../../b",
    "//",
    "\0",
    "\n",
    "%",
    "%00",
    "%zz",
    "=",
    ":",
    "::",
    "0",
    "-1",
    "65536",
    "18446744073709551616",
    "1e999",
    "é",
    "\u{feff}",
    "default",
    "none",
];

/// Damage a few bytes, or cut, repeat or insert a piece.
fn damage(random: &mut Random, bytes: &mut Vec<u8>) {
    for _ in 0..=random.below(4) {
        let at = random.below(bytes.len() + 1);
        let end = (at + random.below(16)).min(bytes.len());
        match random.below(6) {
            0 if at < bytes.len() => bytes[at] = random.next() as u8,
            1 if at < bytes.len() => bytes[at] ^= 1 << random.below(8),
            2 => drop(bytes.drain(at..end)),
            3 => {
                let piece = bytes[at..end].to_vec();
                bytes.splice(at..at, piece);
            }
            4 => drop(bytes.splice(at..end, random.pick(&TEXTS).bytes())),
            _ => bytes.truncate(at.max(bytes.len() / 2)),
        }
    }
}

fn scalar(random: &mut Random) -> Value {
    match random.below(8) {
        0 => Value::Null,
        1 => Value::Bool(random.chance(2)),
        2 => (random.next() as i64).into(),
        3 => (*random.pick(&[0i64, -1, 1, 65535, 65536, i64::MAX, i64::MIN])).into(),
        4 => 1.5e300.into(),
        5 => Value::Array(Vec::new()),
        6 => Value::Object(Default::default()),
        _ => (*random.pick(&TEXTS)).into(),
    }
}

/// Keep the document valid JSON but replace, drop or repeat some values.
fn distort(random: &mut Random, value: &mut Value) {
    if random.chance(12) {
        *value = scalar(random);
        return;
    }
    match value {
        Value::Array(items) => {
            if random.chance(6) && !items.is_empty() {
                let item = random.pick(items).clone();
                items.push(item);
            }
            items.iter_mut().for_each(|item| distort(random, item));
        }
        Value::Object(fields) => {
            let names: Vec<String> = fields.keys().cloned().collect();
            if random.chance(8) && !names.is_empty() {
                fields.remove(random.pick(&names));
            }
            fields.values_mut().for_each(|item| distort(random, item));
        }
        Value::String(text) if random.chance(6) => {
            let mut bytes = std::mem::take(text).into_bytes();
            damage(random, &mut bytes);
            *text = String::from_utf8_lossy(&bytes).into_owned();
        }
        _ => {}
    }
}
