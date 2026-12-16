//! The modes of `--chmod`: octal numbers, or changes such as `u+x,go=rX`.
use anyhow::{bail, ensure, Result};

const READ: u32 = 0o444;
const WRITE: u32 = 0o222;
const EXECUTE: u32 = 0o111;
const SET_ID: u32 = 0o6000;
const STICKY: u32 = 0o1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    Fixed(u32),
    Changes(Vec<Change>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// The bits that this may touch.
    who: u32,
    operator: u8,
    bits: u32,
    /// `X` adds execution to directories and executable files.
    conditional: bool,
    /// `u`, `g` or `o` copies those permissions.
    from: Option<u32>,
}

impl Mode {
    pub fn parse(text: &str) -> Result<Self> {
        if text.starts_with(|c: char| c.is_ascii_digit()) {
            let mode = u32::from_str_radix(text, 8).ok();
            return match mode.filter(|mode| *mode <= 0o7777) {
                Some(mode) => Ok(Self::Fixed(mode)),
                None => bail!("invalid --chmod value {text:?}, expected at most 07777"),
            };
        }
        let mut changes = Vec::new();
        for clause in text.split(',') {
            let start = clause.find(['+', '-', '=']);
            let (users, mut rest) = clause.split_at(start.unwrap_or(0));
            ensure!(start.is_some(), "invalid --chmod value {text:?}");
            let mut who = 0;
            for user in users.bytes() {
                who |= match user {
                    b'u' => 0o4700,
                    b'g' => 0o2070,
                    b'o' => 0o007,
                    b'a' => 0o6777,
                    _ => bail!("invalid --chmod value {text:?}"),
                };
            }
            let all = who == 0;
            while let Some(operator) = rest.bytes().next() {
                let end = rest[1..]
                    .find(['+', '-', '='])
                    .map_or(rest.len(), |n| n + 1);
                let mut change = Change {
                    who: if all { 0o6777 } else { who },
                    operator,
                    bits: 0,
                    conditional: false,
                    from: None,
                };
                for letter in rest[1..end].bytes() {
                    match letter {
                        b'r' => change.bits |= READ,
                        b'w' => change.bits |= WRITE,
                        b'x' => change.bits |= EXECUTE,
                        b'X' => change.conditional = true,
                        b's' => change.bits |= SET_ID,
                        // It has no meaning for other users alone.
                        b't' if change.who != 0o007 => {
                            change.who |= STICKY;
                            change.bits |= STICKY;
                        }
                        b't' => {}
                        b'u' | b'g' | b'o' if end == 2 => {
                            change.from = Some(match letter {
                                b'u' => 6,
                                b'g' => 3,
                                _ => 0,
                            });
                        }
                        _ => bail!("invalid --chmod value {text:?}"),
                    }
                }
                changes.push(change);
                rest = &rest[end..];
            }
        }
        Ok(Self::Changes(changes))
    }

    /// The mode of a copy whose source has `old`.
    pub fn apply(&self, old: u32, directory: bool) -> u32 {
        let changes = match self {
            Self::Fixed(mode) => return *mode,
            Self::Changes(changes) => changes,
        };
        let executable = directory || old & EXECUTE != 0;
        changes.iter().fold(old & 0o7777, |mode, change| {
            let mut bits = change.bits;
            if change.conditional && executable {
                bits |= EXECUTE;
            }
            if let Some(shift) = change.from {
                bits |= (mode >> shift & 7) * 0o111;
            }
            bits &= change.who;
            match change.operator {
                b'+' => mode | bits,
                b'-' => mode & !bits,
                // Copied permissions leave the special bits alone.
                _ if change.from.is_some() => mode & !(change.who & 0o777) | bits,
                _ => mode & !change.who | bits,
            }
        })
    }

    /// The mode of directories that only the destination names. Docker
    /// applies changes to copied files alone.
    pub fn destination(&self) -> Option<u32> {
        match self {
            Self::Fixed(mode) => Some(mode & 0o777),
            Self::Changes(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Recorded from Docker's builder.
    #[test]
    fn changes_have_docker_s_results() {
        // Two files, a directory with setuid, and a private file.
        let sources = [
            (0o644, false),
            (0o750, false),
            (0o4755, true),
            (0o400, false),
        ];
        for (text, expected) in [
            ("u+x", [0o744, 0o750, 0o4755, 0o500]),
            ("+x", [0o755, 0o751, 0o4755, 0o511]),
            ("+w", [0o666, 0o772, 0o4777, 0o622]),
            ("=r", [0o444, 0o444, 0o444, 0o444]),
            ("a=rX", [0o444, 0o555, 0o555, 0o444]),
            ("go-rwx", [0o600, 0o700, 0o4700, 0o400]),
            ("u=rwX,go=rX", [0o644, 0o755, 0o755, 0o644]),
            ("go=u", [0o666, 0o777, 0o4777, 0o444]),
            ("u+s", [0o4644, 0o4750, 0o4755, 0o4400]),
            ("+t", [0o1644, 0o1750, 0o5755, 0o1400]),
            ("o+t", [0o644, 0o750, 0o4755, 0o400]),
            ("g=s", [0o2604, 0o2700, 0o6705, 0o2400]),
            ("ug+rw,o=", [0o660, 0o770, 0o4770, 0o660]),
            ("u-x+w", [0o644, 0o650, 0o4655, 0o600]),
            ("a+r-w", [0o444, 0o554, 0o4555, 0o444]),
            ("u=g,g=o", [0o444, 0o500, 0o4555, 0]),
            ("1777", [0o1777; 4]),
            ("7", [0o007; 4]),
        ] {
            let mode = Mode::parse(text).unwrap();
            let found = sources.map(|(old, directory)| mode.apply(old, directory));
            assert_eq!(
                found.map(|m| format!("{m:o}")),
                expected.map(|m| format!("{m:o}")),
                "{text}"
            );
        }
        for text in ["X", "u", "u+xyz", "888", "10000", "u+x,", "z+x", ""] {
            assert!(Mode::parse(text).is_err(), "{text}");
        }
    }
}
