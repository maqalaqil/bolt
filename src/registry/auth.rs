//! Credentials from Docker's client configuration and its helpers, and the
//! token exchange that registries ask for.
use super::{
    base64,
    http::{Body, Client, Response, Url},
    patience::{Patience, Refusals},
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    env,
    fs::{self, DirBuilder, File},
    io,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// Docker Hub's entry in credential files, for historical reasons.
pub(crate) const HUB: &str = "https://index.docker.io/v1/";
const MAX_REPLY: usize = 1024 * 1024;

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Credentials {
    Password {
        user: String,
        password: String,
    },
    /// Exchanged for an access token instead of a password.
    Identity(String),
    /// Sent to the registry as it is.
    Token(String),
}

// Never print secrets, not even in a panic message.
impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Credentials(..)")
    }
}

impl Credentials {
    /// Docker's AuthConfig, from the API header or a configuration entry.
    pub fn from_json(value: &Value) -> Result<Option<Self>> {
        let text = |key: &str| value[key].as_str().filter(|s| !s.is_empty());
        if let Some(token) = text("identitytoken").or(text("IdentityToken")) {
            return Ok(Some(Self::Identity(token.into())));
        }
        if let Some(token) = text("registrytoken") {
            return Ok(Some(Self::Token(token.into())));
        }
        if let (Some(user), Some(password)) = (text("username"), text("password")) {
            return Ok(Some(Self::Password {
                user: user.into(),
                password: password.into(),
            }));
        }
        let Some(encoded) = text("auth") else {
            return Ok(None);
        };
        let pair = String::from_utf8(base64::decode(encoded)?)?;
        let (user, password) = pair.split_once(':').context("invalid auth entry")?;
        Ok(Some(Self::Password {
            user: user.into(),
            password: password.trim_end_matches('\0').into(),
        }))
    }
}

impl Credentials {
    /// Docker's X-Registry-Auth header: base64 of an AuthConfig. Clients also
    /// send it empty.
    pub fn from_header(text: &str) -> Result<Option<Self>> {
        if text.is_empty() {
            return Ok(None);
        }
        let json = base64::decode(text).context("invalid X-Registry-Auth header")?;
        if json.is_empty() {
            return Ok(None);
        }
        Self::from_json(&serde_json::from_slice(&json).context("invalid X-Registry-Auth header")?)
    }
}

pub(crate) fn config_path() -> Result<PathBuf> {
    let directory = match env::var_os("DOCKER_CONFIG").filter(|v| !v.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => {
            PathBuf::from(env::var_os("HOME").context("set HOME or DOCKER_CONFIG")?).join(".docker")
        }
    };
    Ok(directory.join("config.json"))
}

pub(crate) fn read_config() -> Result<Value> {
    let Ok(path) = config_path() else {
        return Ok(Value::Null);
    };
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("invalid JSON in {}", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Value::Null),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// The helper responsible for a registry, if any.
pub(crate) fn helper<'a>(config: &'a Value, key: &str) -> Option<&'a str> {
    config["credHelpers"][key]
        .as_str()
        .or(config["credsStore"].as_str())
        .filter(|name| !name.is_empty())
}

pub(crate) fn run_helper(name: &str, action: &str, input: &str) -> Result<Vec<u8>> {
    ensure!(
        name.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)),
        "invalid credential helper name {name:?}"
    );
    let program = format!("docker-credential-{name}");
    let mut child = Command::new(&program)
        .arg(action)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .with_context(|| format!("starting credential helper {program}"))?;
    let sent = child
        .stdin
        .take()
        .context("missing helper input")?
        .write_all(input.as_bytes());
    let output = child.wait_with_output()?;
    if !output.status.success() {
        // Helpers print their message, such as "credentials not found in
        // native keychain", on standard output.
        let text = String::from_utf8_lossy(&output.stdout);
        anyhow::bail!("{program} {action}: {}", text.trim());
    }
    sent?;
    Ok(output.stdout)
}

/// Find saved credentials for a registry host, or None to stay anonymous.
pub(crate) fn lookup(registry: &str) -> Result<Option<Credentials>> {
    let config = read_config()?;
    let key = key(registry);
    if let Some(name) = helper(&config, key) {
        return match run_helper(name, "get", key) {
            Ok(bytes) => {
                let reply: Value =
                    serde_json::from_slice(&bytes).context("invalid credential helper reply")?;
                let (Some(user), Some(secret)) =
                    (reply["Username"].as_str(), reply["Secret"].as_str())
                else {
                    anyhow::bail!("incomplete credential helper reply");
                };
                Ok(Some(if user == "<token>" {
                    Credentials::Identity(secret.into())
                } else {
                    Credentials::Password {
                        user: user.into(),
                        password: secret.into(),
                    }
                }))
            }
            Err(e) if e.to_string().contains("credentials not found") => Ok(None),
            Err(e) => Err(e),
        };
    }
    let Some(entries) = config["auths"].as_object() else {
        return Ok(None);
    };
    let entry = entries.get(key).or_else(|| {
        entries
            .iter()
            .find(|(saved, _)| host(saved) == host(key))
            .map(|(_, entry)| entry)
    });
    entry.map_or(Ok(None), Credentials::from_json)
}

fn key(registry: &str) -> &str {
    if registry == "docker.io" {
        HUB
    } else {
        registry
    }
}

fn write_config(config: &Value) -> Result<PathBuf> {
    let path = config_path()?;
    write_private(&path, &serde_json::to_vec_pretty(config)?)?;
    Ok(path)
}

/// Replace a settings file in one step. Only its owner may read it.
pub(super) fn write_private(path: &Path, content: &[u8]) -> Result<()> {
    let directory = path.parent().context("invalid configuration path")?;
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)?;
    // Keep a link that points to a synchronized folder or a repository.
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let temporary = target.with_extension(format!("json.bolt-{}", std::process::id()));
    let result = (|| -> Result<()> {
        let mut file = File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(content)?;
        file.sync_all()?;
        fs::rename(&temporary, &target)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.with_context(|| format!("writing {}", path.display()))
}

/// Keep credentials. Returns the file if they went there unencrypted.
pub(crate) fn save(registry: &str, user: &str, password: &str) -> Result<Option<PathBuf>> {
    let mut config = read_config()?;
    let key = key(registry);
    if let Some(name) = helper(&config, key) {
        let entry = json!({"ServerURL": key, "Username": user, "Secret": password});
        run_helper(name, "store", &entry.to_string())?;
        return Ok(None);
    }
    if config.is_null() {
        config = json!({});
    }
    let root = config
        .as_object_mut()
        .context("Docker's configuration is not a JSON object")?;
    let entries = root
        .entry("auths")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .context("auths in Docker's configuration is not a JSON object")?;
    let encoded = base64::encode(format!("{user}:{password}").as_bytes());
    entries.insert(key.to_owned(), json!({"auth": encoded}));
    write_config(&config).map(Some)
}

/// Forget credentials. Returns false if there were none.
pub(crate) fn erase(registry: &str) -> Result<bool> {
    let mut config = read_config()?;
    let key = key(registry);
    let mut found = false;
    if let Some(name) = helper(&config, key) {
        // Helpers do not agree on what erasing a missing entry means.
        if run_helper(name, "get", key).is_ok() {
            run_helper(name, "erase", key)?;
            found = true;
        }
    }
    if let Some(entries) = config["auths"].as_object_mut() {
        let before = entries.len();
        entries.retain(|saved, _| host(saved) != host(key));
        if entries.len() != before {
            found = true;
            write_config(&config)?;
        }
    }
    Ok(found)
}

/// Old clients saved full addresses as keys.
fn host(key: &str) -> &str {
    let key = key.split_once("://").map_or(key, |(_, rest)| rest);
    key.split('/').next().unwrap_or_default()
}

/// One WWW-Authenticate challenge.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Challenge {
    pub scheme: String,
    values: Vec<(String, String)>,
}

impl Challenge {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.values
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    pub fn parse(text: &str) -> Self {
        let (scheme, mut rest) = text.trim().split_once(' ').unwrap_or((text.trim(), ""));
        let mut challenge = Self {
            scheme: scheme.to_ascii_lowercase(),
            values: Vec::new(),
        };
        while let Some((name, tail)) = rest.split_once('=') {
            let name = name.trim_matches([' ', ',']).to_ascii_lowercase();
            let mut value = String::new();
            if let Some(quoted) = tail.strip_prefix('"') {
                let mut chars = quoted.char_indices();
                let mut end = quoted.len();
                while let Some((at, c)) = chars.next() {
                    match c {
                        '"' => {
                            end = at + 1;
                            break;
                        }
                        '\\' => value.extend(chars.next().map(|(_, c)| c)),
                        _ => value.push(c),
                    }
                }
                rest = &quoted[end..];
            } else {
                let end = tail.find(',').unwrap_or(tail.len());
                value.push_str(tail[..end].trim());
                rest = &tail[end..];
            }
            challenge.values.push((name, value));
        }
        challenge
    }
}

pub(super) fn escape(text: &str) -> String {
    let mut escaped = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            escaped.push(char::from(byte));
        } else {
            escaped.push_str(&format!("%{byte:02X}"));
        }
    }
    escaped
}

fn basic(user: &str, password: &str) -> String {
    format!(
        "Basic {}",
        base64::encode(format!("{user}:{password}").as_bytes())
    )
}

/// Answer a 401 response. Returns the Authorization header for a retry, or
/// None if nothing can be added to the refused request.
pub(super) fn answer(
    client: &Client,
    refused: &Response,
    scope: &str,
    credentials: Option<&Credentials>,
    patience: &Patience,
) -> Result<Option<String>> {
    if let Some(Credentials::Token(token)) = credentials {
        return Ok(Some(format!("Bearer {token}")));
    }
    let challenges: Vec<_> = refused
        .headers("www-authenticate")
        .map(Challenge::parse)
        .collect();
    if let Some(challenge) = challenges.iter().find(|c| c.scheme == "bearer") {
        let mut refusals = Refusals::default();
        loop {
            patience.ready()?;
            let reply = token(client, refused, challenge, scope, credentials)?;
            if let Some(reply) = patience.check(reply, &mut refusals)? {
                return granted(reply, credentials.is_some()).map(Some);
            }
        }
    }
    if challenges.iter().any(|c| c.scheme == "basic") {
        if let Some(Credentials::Password { user, password }) = credentials {
            return Ok(Some(basic(user, password)));
        }
    }
    Ok(None)
}

/// Ask the server that the challenge names for a token.
fn token<'a>(
    client: &'a Client,
    refused: &Response,
    challenge: &Challenge,
    scope: &str,
    credentials: Option<&Credentials>,
) -> Result<Response<'a>> {
    let realm = Url::parse(challenge.get("realm").context("token realm is missing")?)?;
    // Credentials go to this address. An encrypted registry must not send
    // them, or the request for a token, over an open connection.
    ensure!(
        realm.origin.secure
            || (!refused.origin().secure && realm.origin == *refused.origin())
            || client.settings().insecure(&realm.origin),
        "refusing to ask for a token over plain HTTP at {realm}"
    );
    let service = challenge.get("service").unwrap_or_default();
    if let Some(Credentials::Identity(secret)) = credentials {
        let form = format!(
            "grant_type=refresh_token&client_id=bolt&service={}&scope={}&refresh_token={}",
            escape(service),
            escape(scope),
            escape(secret)
        );
        let kind = [("Content-Type", "application/x-www-form-urlencoded")];
        client.send("POST", &realm, &kind, Body::Bytes(form.as_bytes()))
    } else {
        let mut url = realm.clone();
        for (key, value) in [("service", service), ("scope", scope)] {
            if !value.is_empty() {
                url.path
                    .push(if url.path.contains('?') { '&' } else { '?' });
                url.path.push_str(&format!("{key}={}", escape(value)));
            }
        }
        let header = match credentials {
            Some(Credentials::Password { user, password }) => Some(basic(user, password)),
            _ => None,
        };
        let headers: Vec<_> = header
            .iter()
            .map(|h| ("Authorization", h.as_str()))
            .collect();
        client.get(&url, &headers)
    }
}

fn granted(mut reply: Response, known: bool) -> Result<String> {
    let body = reply.body(MAX_REPLY)?;
    if matches!(reply.status, 400 | 401 | 403) {
        return Err(super::client::Denied(if known {
            "incorrect username or password".into()
        } else {
            "authentication required".into()
        })
        .into());
    }
    ensure!(
        reply.status == 200,
        "token request to {} failed (HTTP {})",
        reply.origin().authority(),
        reply.status
    );
    let reply: Value = serde_json::from_slice(&body).context("invalid token response")?;
    let token = ["token", "access_token"]
        .iter()
        .find_map(|key| reply[*key].as_str().filter(|t| !t.is_empty()))
        .context("token response has no token")?;
    Ok(format!("Bearer {token}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn challenges_keep_commas_and_escapes_inside_quotes() {
        let challenge = Challenge::parse(
            r#"Bearer realm="https://auth.example/token",service="a \"b\"", scope="repository:x:pull,push",error=invalid_token"#,
        );
        assert_eq!(challenge.scheme, "bearer");
        assert_eq!(challenge.get("realm"), Some("https://auth.example/token"));
        assert_eq!(challenge.get("service"), Some("a \"b\""));
        assert_eq!(challenge.get("scope"), Some("repository:x:pull,push"));
        assert_eq!(challenge.get("error"), Some("invalid_token"));
        assert_eq!(Challenge::parse("Basic").scheme, "basic");
        assert_eq!(Challenge::parse("Basic realm=\"x").get("realm"), Some("x"));
    }

    #[test]
    fn credentials_accept_every_docker_form_and_never_print() -> Result<()> {
        let password = Credentials::Password {
            user: "me".into(),
            password: "p:w".into(),
        };
        for entry in [
            json!({"auth":"bWU6cDp3"}),
            json!({"username":"me","password":"p:w","auth":""}),
        ] {
            assert_eq!(Credentials::from_json(&entry)?, Some(password.clone()));
        }
        assert_eq!(
            Credentials::from_json(&json!({"username":"me","identitytoken":"t"}))?,
            Some(Credentials::Identity("t".into()))
        );
        assert_eq!(Credentials::from_json(&json!({}))?, None);
        assert!(Credentials::from_json(&json!({"auth":"bWU="})).is_err());
        assert!(!format!("{password:?}").contains("p:w"));
        assert_eq!(escape("repository:a/b:pull"), "repository%3Aa%2Fb%3Apull");
        Ok(())
    }
}
