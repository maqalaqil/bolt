//! Requests other than a pull that need a registry.
use super::{local::Local, Head, Invalid, Reply};
use crate::{
    api::{filters::decode_query_value, query_args},
    image::name::Remote,
    registry::{self, client, login, pull::Progress, search, Credentials},
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::path::Path;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Route {
    Create,
    Push(String),
    Auth,
    Search,
    Distribution(String),
    Local(Local),
}

impl Route {
    pub fn streams(&self) -> bool {
        matches!(self, Self::Local(route) if route.streams())
    }

    pub fn needs_state(&self) -> bool {
        matches!(self, Self::Local(route) if route.needs_state())
    }

    pub fn find(method: &str, path: &str) -> Option<Self> {
        let name = |start: &str, end: &str| {
            let encoded = path.strip_prefix(start)?.strip_suffix(end)?;
            decode_query_value(encoded).ok()
        };
        match (method, path) {
            ("POST", "/images/create") => Some(Self::Create),
            ("POST", "/auth") => Some(Self::Auth),
            ("GET", "/images/search") => Some(Self::Search),
            ("POST", _) if path.ends_with("/push") => name("/images/", "/push").map(Self::Push),
            ("GET", _) if path.starts_with("/distribution/") => {
                name("/distribution/", "/json").map(Self::Distribution)
            }
            _ => Local::find(method, path).map(Self::Local),
        }
    }
}

fn invalid(e: anyhow::Error) -> anyhow::Error {
    Invalid(format!("{e:#}")).into()
}

fn credentials(head: &Head) -> Result<Option<Credentials>> {
    Credentials::from_header(head.auth.as_deref().unwrap_or_default())
}

fn push_target(name: &str, query: &str) -> Result<Remote> {
    let mut args = query_args(query)?;
    let mut text = |key| args.remove(key).map(decode_query_value).transpose();
    let tag = text("tag")?.filter(|tag| !tag.is_empty());
    let platform = text("platform")?.filter(|platform| !platform.is_empty());
    ensure!(args.is_empty(), "unsupported push option");
    ensure!(
        platform.is_none(),
        "a local image has one platform, push it without --platform"
    );
    let remote = match tag {
        Some(tag) => Remote::parse(&format!("{name}:{tag}"))?,
        None => Remote::parse(name)?,
    };
    ensure!(
        remote.tag.is_some() && remote.digest.is_none(),
        "pushing all tags of a repository is unsupported, choose a tag"
    );
    Ok(remote)
}

pub(super) fn push(base: &Path, head: &Head, name: &str, reply: &Reply) -> Result<()> {
    let remote = push_target(name, &head.query).map_err(invalid)?;
    let credentials = credentials(head).map_err(invalid)?;
    let pushed = registry::push_remote(base, &remote, credentials, reply)?;
    let tag = remote.reference();
    reply.message(&format!(
        "{tag}: digest: {} size: {}",
        pushed.digest, pushed.size
    ));
    reply.value(&json!({
        "progressDetail": {},
        "aux": {"Tag": tag, "Digest": pushed.digest, "Size": pushed.size}
    }));
    Ok(())
}

pub(super) fn auth(body: &[u8]) -> Result<Value> {
    let parse = || -> Result<_> {
        let entry: Value = serde_json::from_slice(body).context("invalid login request")?;
        let host = login::registry(entry["serveraddress"].as_str().unwrap_or_default())?;
        let credentials = Credentials::from_json(&entry)?.context("missing credentials")?;
        Ok((host, credentials))
    };
    let (host, credentials) = parse().map_err(invalid)?;
    client::check(&registry::client()?, &host, &credentials)?;
    Ok(json!({"Status": "Login Succeeded", "IdentityToken": ""}))
}

fn query(text: &str) -> Result<search::Query> {
    let mut args = query_args(text)?;
    let mut text = |key| args.remove(key).map(decode_query_value).transpose();
    let mut query = search::Query {
        term: text("term")?.context("missing search term")?,
        ..Default::default()
    };
    if let Some(limit) = text("limit")?.filter(|limit| !limit.is_empty() && limit != "0") {
        query.limit = Some(limit.parse().context("invalid search limit")?);
    }
    let filters = text("filters")?.filter(|filters| !filters.is_empty());
    ensure!(args.is_empty(), "unsupported search option");
    if let Some(filters) = filters {
        let filters: Value = serde_json::from_str(&filters).context("invalid search filters")?;
        for (key, values) in filters.as_object().context("invalid search filters")? {
            // Older clients send a list, newer ones a map of flags.
            let values: Vec<&str> = match values {
                Value::Array(list) => list.iter().filter_map(Value::as_str).collect(),
                Value::Object(map) => map.keys().map(String::as_str).collect(),
                _ => anyhow::bail!("invalid search filters"),
            };
            for value in values {
                query.filter(key, value)?;
            }
        }
    }
    Ok(query)
}

pub(super) fn search(head: &Head) -> Result<Value> {
    let query = query(&head.query).map_err(invalid)?;
    Ok(Value::Array(search::search(&registry::client()?, &query)?))
}

/// The answer is one document, so nobody can learn why it takes longer.
struct Quiet<'a>(&'a Reply);

impl Progress for Quiet<'_> {
    fn message(&self, _: &str) {}
    fn layer(&self, _: &str, _: &str) {}
    fn bytes(&self, _: &str, _: &str, _: u64, _: u64) {}
    fn cancelled(&self) -> bool {
        self.0.cancelled()
    }
}

pub(super) fn distribution(head: &Head, name: &str, reply: &Reply) -> Result<Value> {
    let remote = Remote::parse(name).map_err(invalid)?;
    let credentials = credentials(head).map_err(invalid)?;
    let client = registry::client()?;
    let quiet = Quiet(reply);
    let repository = client::Repository::new(&client, &remote, "pull", credentials, &quiet)?;
    let manifest = repository.manifest(remote.reference())?;
    let platforms: Vec<_> = match manifest.json["manifests"].as_array() {
        Some(entries) => entries.iter().map(|e| e["platform"].clone()).collect(),
        None => {
            let digest = manifest.json["config"]["digest"].as_str();
            let bytes = repository.small_blob(digest.context("missing configuration")?, 1 << 24)?;
            let config: Value = serde_json::from_slice(&bytes)?;
            let mut platform = json!({"architecture": config["architecture"], "os": config["os"]});
            if config["variant"].is_string() {
                platform["variant"] = config["variant"].clone();
            }
            vec![platform]
        }
    };
    Ok(json!({
        "Descriptor": {
            "mediaType": manifest.kind,
            "digest": manifest.digest,
            "size": manifest.bytes.len()
        },
        "Platforms": platforms
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_registry_requests_leave_the_daemon() {
        for (method, path, route) in [
            ("POST", "/images/create", Some(Route::Create)),
            ("POST", "/auth", Some(Route::Auth)),
            ("GET", "/images/search", Some(Route::Search)),
            (
                "POST",
                "/images/host:5000/a/b/push",
                Some(Route::Push("host:5000/a/b".into())),
            ),
            (
                "GET",
                "/distribution/a%2Fb:1/json",
                Some(Route::Distribution("a/b:1".into())),
            ),
            ("GET", "/images/json", None),
            ("GET", "/images/search/json", None),
            ("POST", "/images/a/tag", None),
        ] {
            assert_eq!(Route::find(method, path), route, "{method} {path}");
        }
    }

    #[test]
    fn pushes_and_searches_reject_what_they_cannot_do() {
        let target = |query: &str| push_target("host:5000/a/b", query);
        assert_eq!(target("tag=v1").unwrap().local(), "host:5000/a/b:v1");
        for bad in ["", "tag=", "tag=v1&platform=linux", "tag=v1&force=1"] {
            assert!(target(bad).is_err(), "{bad}");
        }
        let parsed =
            query("term=nginx&limit=5&filters=%7B%22stars%22%3A%7B%223%22%3Atrue%7D%7D").unwrap();
        assert_eq!((parsed.limit, parsed.stars), (Some(5), 3));
        let parsed = query("term=a&limit=0&filters=%7B%22is-official%22%3A%5B%22true%22%5D%7D");
        assert_eq!(parsed.unwrap().official, Some(true));
        for bad in ["", "term=a&limit=x", "term=a&other=1", "term=a&filters=3"] {
            assert!(query(bad).is_err(), "{bad}");
        }
    }
}
