//! SHA-256 with the processor's own instructions where it has them. Layers
//! are large enough for that to decide how long a pull takes.
use ring::digest::{Context, SHA256};
use std::fmt::Write;

pub(crate) struct Hasher(Context);

impl Hasher {
    pub fn new() -> Self {
        Self(Context::new(&SHA256))
    }

    pub fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }

    #[allow(dead_code)] // For the build engine.
    pub fn bytes(self) -> [u8; 32] {
        let digest = self.0.finish();
        digest.as_ref().try_into().expect("a SHA-256 digest")
    }

    /// 64 lowercase digits, without the algorithm's name.
    pub fn finish(self) -> String {
        self.0
            .finish()
            .as_ref()
            .iter()
            .fold(String::with_capacity(64), |mut text, byte| {
                let _ = write!(text, "{byte:02x}");
                text
            })
    }
}

pub(crate) fn of(data: &[u8]) -> String {
    let mut hasher = Hasher::new();
    hasher.update(data);
    hasher.finish()
}

/// The 64 digits of a `sha256:` digest in a manifest.
pub(crate) fn parse(text: &str) -> anyhow::Result<&str> {
    text.strip_prefix("sha256:")
        .filter(|hex| {
            hex.len() == 64
                && hex
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
        .ok_or_else(|| anyhow::anyhow!("unsupported digest {text:?}, expected sha256"))
}
