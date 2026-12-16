//! The record that Bolt Desktop keeps about its own WSL guest.
use std::{io, path::Path};

const HOME: &str = "/home/bolt";
const ENGINE: &str = "/home/bolt/.bolt-desktop/bolt";
/// WSL shows this folder in every distribution of the Windows user.
const SHARED: &str = "/mnt/wsl/bolt/docker.sock";
const SOCKET: &str = "/home/bolt/.bolt-desktop/docker.sock";

pub struct Guest {
    name: String,
    token: String,
}

fn hex(text: &str, length: usize) -> bool {
    text.len() == length
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Guest {
    /// Anything unexpected is refused, because the name goes to wsl.exe.
    pub fn parse(record: &str) -> Option<Self> {
        let record: serde_json::Value = serde_json::from_str(record).ok()?;
        let name = record["name"].as_str()?;
        let token = record["token"].as_str()?;
        let valid = hex(name.strip_prefix("Bolt-")?, 24)
            && hex(token, 64)
            && record["ready"].as_bool() == Some(true);
        valid.then(|| Self {
            name: name.to_owned(),
            token: token.to_owned(),
        })
    }

    pub fn load(folder: &Path) -> io::Result<Self> {
        let missing = "Bolt's Linux guest is not set up yet. Open Bolt once, then try again.";
        let record = std::fs::read_to_string(folder.join("runtime.json"))
            .map_err(|_| io::Error::other(missing))?;
        Self::parse(&record).ok_or_else(|| io::Error::other(missing))
    }

    fn arguments(&self, command: &[&str]) -> Vec<String> {
        let prefix = [
            "--distribution",
            &self.name,
            "--user",
            "bolt",
            "--cd",
            HOME,
            "--exec",
        ];
        prefix
            .iter()
            .chain(command)
            .map(ToString::to_string)
            .collect()
    }

    pub fn identity(&self) -> Vec<String> {
        self.arguments(&["/bin/cat", "/etc/bolt-runtime-id"])
    }

    pub fn is(&self, identity: &[u8]) -> bool {
        identity.trim_ascii() == self.token.as_bytes()
    }

    pub fn relay(&self) -> Vec<String> {
        self.arguments(&[ENGINE, "relay", SHARED, SOCKET])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_a_complete_record() {
        let record = |name: &str, token: &str, ready| {
            format!(r#"{{"name":"{name}","token":"{token}","ready":{ready}}}"#)
        };
        let (name, token) = (format!("Bolt-{}", "a1".repeat(12)), "0f".repeat(32));
        let guest = Guest::parse(&record(&name, &token, true)).unwrap();
        assert!(guest.is(format!("{token}\n").as_bytes()) && !guest.is(b""));
        assert_eq!(guest.relay()[1], name);
        assert!(Guest::parse(&record(&name, &token, false)).is_none());
        assert!(Guest::parse(&record("Ubuntu", &token, true)).is_none());
        assert!(Guest::parse(&record("Bolt-a --shutdown", &token, true)).is_none());
        assert!(Guest::parse(&record(&name, "short", true)).is_none());
        assert!(Guest::parse("{").is_none());
    }
}
