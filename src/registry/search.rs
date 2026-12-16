//! Search Docker Hub, the only registry that still offers it.
use super::http::{Client, Url};
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::ffi::OsString;

const USAGE: &str =
    "usage: bolt search [--limit N] [--filter is-official=true|stars=N]... [--no-trunc] TERM";
const ADDRESS: &str = "https://index.docker.io/v1/search";
const MAX_REPLY: usize = 4 * 1024 * 1024;

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Query {
    pub term: String,
    pub limit: Option<u32>,
    pub official: Option<bool>,
    pub stars: u64,
}

impl Query {
    pub fn filter(&mut self, key: &str, value: &str) -> Result<()> {
        match key {
            "is-official" => {
                self.official = Some(value.parse().context("is-official is true or false")?);
            }
            "stars" => self.stars = value.parse().context("stars is a number")?,
            _ => bail!("unsupported search filter {key:?}"),
        }
        Ok(())
    }

    fn check(&self) -> Result<()> {
        ensure!(!self.term.trim().is_empty(), "missing search term");
        ensure!(
            self.limit.is_none_or(|n| (1..=100).contains(&n)),
            "the search limit must be between 1 and 100"
        );
        let host = self.term.split_once('/').map(|(host, _)| host);
        ensure!(
            host.is_none_or(|h| h == "docker.io" || !h.contains(['.', ':'])),
            "only Docker Hub can be searched"
        );
        Ok(())
    }

    fn wants(&self, entry: &Value) -> bool {
        self.official
            .is_none_or(|official| entry["is_official"].as_bool() == Some(official))
            && entry["star_count"].as_u64().unwrap_or(0) >= self.stars
    }
}

/// Docker's list of results.
pub(crate) fn search(client: &Client, query: &Query) -> Result<Vec<Value>> {
    query.check()?;
    let term = query.term.trim().trim_start_matches("docker.io/");
    let url = Url::parse(&format!(
        "{ADDRESS}?q={}&n={}",
        super::auth::escape(term),
        query.limit.unwrap_or(25)
    ))?;
    let mut reply = client.get(&url, &[])?;
    ensure!(reply.status == 200, "search failed (HTTP {})", reply.status);
    let found: Value =
        serde_json::from_slice(&reply.body(MAX_REPLY)?).context("invalid search results")?;
    let entries = found["results"].as_array().context("missing results")?;
    Ok(entries
        .iter()
        .filter(|entry| query.wants(entry))
        .cloned()
        .collect())
}

/// Descriptions come from strangers. Keep them on one line and harmless.
fn line(text: &str, limit: usize) -> String {
    let clean = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>();
    if clean.chars().count() <= limit {
        return clean;
    }
    let start: String = clean.chars().take(limit - 1).collect();
    format!("{start}…")
}

fn parse(args: &[OsString]) -> Result<(Query, bool)> {
    let mut query = Query::default();
    let mut full = false;
    let mut args = args.iter().map(|arg| arg.to_str().context(USAGE));
    while let Some(arg) = args.next() {
        let arg = arg?;
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value)),
            _ => (arg, None),
        };
        let mut value = || inline.map_or_else(|| args.next().context(USAGE)?, Ok);
        match name {
            "--limit" => query.limit = Some(value()?.parse().context(USAGE)?),
            "--filter" | "-f" => {
                let (key, value) = value()?.split_once('=').context(USAGE)?;
                query.filter(key, value)?;
            }
            "--no-trunc" if inline.is_none() => full = true,
            _ if name.starts_with('-') || !query.term.is_empty() => bail!("{USAGE}"),
            _ => arg.clone_into(&mut query.term),
        }
    }
    ensure!(!query.term.is_empty(), "{USAGE}");
    Ok((query, full))
}

pub(crate) fn command(args: &[OsString]) -> Result<i32> {
    let (query, full) = parse(args)?;
    let client = Client::new(super::settings::Settings::load()?);
    let limit = if full { usize::MAX } else { 45 };
    println!(
        "{:<40} {:<45} {:>6} OFFICIAL",
        "NAME", "DESCRIPTION", "STARS"
    );
    for entry in search(&client, &query)? {
        let text = |key: &str| entry[key].as_str().unwrap_or_default();
        println!(
            "{:<40} {:<45} {:>6} {}",
            line(text("name"), 255),
            line(text("description"), limit),
            entry["star_count"].as_u64().unwrap_or(0),
            if entry["is_official"] == true {
                "[OK]"
            } else {
                ""
            }
        );
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args(args: &[&str]) -> Vec<OsString> {
        args.iter().map(Into::into).collect()
    }

    #[test]
    fn queries_are_checked_before_any_request() {
        let parsed = |list: &[&str]| parse(&args(list)).and_then(|(q, _)| q.check().map(|()| q));
        let query = parsed(&[
            "--limit=5",
            "-f",
            "stars=10",
            "--filter=is-official=true",
            "nginx",
        ]);
        let query = query.unwrap();
        assert_eq!((query.limit, query.stars), (Some(5), 10));
        assert!(query.wants(&json!({"is_official": true, "star_count": 10})));
        assert!(!query.wants(&json!({"is_official": false, "star_count": 90})));
        assert!(!query.wants(&json!({"is_official": true, "star_count": 9})));
        assert!(parsed(&["team/app"]).is_ok());
        for bad in [
            &[][..],
            &["a", "b"],
            &["--limit", "101", "a"],
            &["--filter", "is-automated=true", "a"],
            &["quay.io/app"],
        ] {
            assert!(parsed(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn descriptions_stay_on_one_harmless_line() {
        assert_eq!(line("a\n b\u{1b}[31m", 20), "a b[31m");
        assert_eq!(line("abcdef", 4), "abc…");
    }
}
