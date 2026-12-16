//! Messages for people on standard error and for callers in a log file.
use anyhow::{bail, Result};
use std::{fs::OpenOptions, io::Write, path::PathBuf, time::SystemTime};

#[derive(Default)]
pub(super) struct Log {
    pub path: Option<PathBuf>,
    json: bool,
}

impl Log {
    pub fn format(&mut self, name: &str) -> Result<()> {
        self.json = match name {
            "json" => true,
            "text" | "" => false,
            _ => bail!("unknown log format {name:?}, expected text or json"),
        };
        Ok(())
    }

    /// Something in a configuration that has no effect.
    pub fn warning(&self, message: &str) {
        if !self.append("warning", message) {
            eprintln!("bolt: warning: {message}");
        }
    }

    pub fn error(&self, message: &str) {
        self.append("error", message);
        eprintln!("bolt: {message}");
    }

    fn append(&self, level: &str, message: &str) -> bool {
        let Some(path) = &self.path else {
            return false;
        };
        let time = super::sys::timestamp(SystemTime::now());
        let line = if self.json {
            serde_json::json!({"level": level, "msg": message, "time": time}).to_string()
        } else {
            format!("time={time:?} level={level} msg={message:?}")
        };
        let file = OpenOptions::new().create(true).append(true).open(path);
        // The message still reaches standard error.
        file.and_then(|mut file| writeln!(file, "{line}")).is_ok()
    }
}
