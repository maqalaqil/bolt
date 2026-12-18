//! The registry side of a pull or push: one repository on one registry.
use super::{
    auth::{self, Credentials},
    http::{Client, Origin, Response, Url},
    patience::{self, Limited, Patience, Refusals},
    pull::Progress,
    settings::Settings,
};
use crate::image::{digest, name::Remote};
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::{
    fmt,
    sync::{Mutex, OnceLock},
};

pub(crate) const INDEX: [&str; 2] = [
    "application/vnd.oci.image.index.v1+json",
    "application/vnd.docker.distribution.manifest.list.v2+json",
];
pub(crate) const MANIFEST: [&str; 2] = [
    "application/vnd.oci.image.manifest.v1+json",
    "application/vnd.docker.distribution.manifest.v2+json",
];
const MAX_MANIFEST: usize = 8 * 1024 * 1024;

/// Nothing with this name, or nothing that this account may see.
#[derive(Debug)]
pub(crate) struct NotFound(pub String);
#[derive(Debug)]
pub(crate) struct Denied(pub String);

impl fmt::Display for NotFound {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl fmt::Display for Denied {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for NotFound {}
impl std::error::Error for Denied {}

pub(crate) struct Manifest {
    pub bytes: Vec<u8>,
    pub json: Value,
    pub kind: String,
    pub digest: String,
}

pub(crate) struct Repository<'a> {
    client: &'a Client,
    /// Addresses to try, best first, until one of them answers.
    origins: Vec<Origin>,
    active: OnceLock<Origin>,
    prefix: String,
    path: String,
    /// How errors name this repository.
    name: String,
    actions: &'static str,
    credentials: Option<Credentials>,
    authorization: Mutex<Option<String>>,
    pub(super) patience: Patience<'a>,
}

/// An encrypted connection first. Only registries that the settings call
/// insecure may be reached without one.
pub(crate) fn origins(settings: &Settings, host: &str) -> Result<Vec<Origin>> {
    if host == "docker.io" {
        return Ok(vec![Origin::parse(true, "registry-1.docker.io")?]);
    }
    let secure = Origin::parse(true, host)?;
    let mut origins = vec![secure.clone()];
    if settings.insecure(&secure) {
        origins.push(Origin::parse(false, host)?);
    }
    Ok(origins)
}

/// Ask a registry if it accepts these credentials.
pub(crate) fn check(client: &Client, registry: &str, credentials: &Credentials) -> Result<()> {
    let mut failure = None;
    for origin in origins(client.settings(), registry)? {
        match greet(client, &origin.url("/v2/"), credentials) {
            Ok(()) => return Ok(()),
            Err(e) if e.is::<Denied>() || e.is::<Limited>() => return Err(e),
            Err(e) => failure = Some(e),
        }
    }
    Err(failure.context("no registry address")?)
}

fn greet(client: &Client, url: &Url, credentials: &Credentials) -> Result<()> {
    let denied = || Denied("incorrect username or password".into());
    // The user waits at a prompt, so a refusal is final at once.
    let patience = Patience::new(url.origin.authority(), true, None);
    let allowed = |reply| {
        let reply = patience.check(reply, &mut Refusals::default())?;
        reply.context("the registry refused the request")
    };
    let mut reply = allowed(client.get(url, &[])?)?;
    if reply.status == 401 {
        let _ = reply.body(64 * 1024);
        let header = auth::answer(client, &reply, "", Some(credentials), &patience)?;
        let header = header.ok_or_else(denied)?;
        reply = allowed(client.get(url, &[("Authorization", &header)])?)?;
    }
    match reply.status {
        200 => Ok(()),
        401 | 403 => Err(denied().into()),
        status => bail!("{url} is not a container registry (HTTP {status})"),
    }
}

impl<'a> Repository<'a> {
    pub fn new(
        client: &'a Client,
        remote: &Remote,
        actions: &'static str,
        credentials: Option<Credentials>,
        progress: &'a dyn Progress,
    ) -> Result<Self> {
        Ok(Self {
            patience: Patience::new(
                remote.registry.clone(),
                credentials.is_some(),
                Some(progress),
            ),
            client,
            origins: origins(client.settings(), &remote.registry)?,
            active: OnceLock::new(),
            prefix: String::new(),
            path: remote.path.clone(),
            name: remote.familiar(),
            actions,
            credentials,
            authorization: Mutex::default(),
        })
    }

    /// A pull-through mirror of Docker Hub. Its own credentials apply. It only
    /// waits for requests after `wait_with`, as others may answer at once.
    pub fn mirror(client: &'a Client, address: &Url, remote: &Remote) -> Result<Self> {
        ensure!(
            address.origin.secure || client.settings().insecure(&address.origin),
            "mirror {address} uses plain HTTP, list its host in insecure-registries"
        );
        let credentials = auth::lookup(&address.origin.authority())?;
        Ok(Self {
            patience: Patience::new(address.origin.authority(), credentials.is_some(), None),
            client,
            origins: vec![address.origin.clone()],
            active: OnceLock::new(),
            prefix: address.path.trim_end_matches('/').to_owned(),
            path: remote.path.clone(),
            name: remote.familiar(),
            actions: "pull",
            credentials,
            authorization: Mutex::default(),
        })
    }

    /// True before the first answer from a registry that has more than one
    /// address to try (HTTPS, then plain HTTP for an insecure registry).
    pub fn unsettled(&self) -> bool {
        self.active.get().is_none() && self.origins.len() > 1
    }

    fn url(&self, origin: &Origin, tail: &str) -> Url {
        origin.url(&format!("{}/v2/{}/{tail}", self.prefix, self.path))
    }

    /// Run a request on the working address, with authorization as needed.
    pub fn request(
        &self,
        tail: &str,
        mut send: impl FnMut(&'a Client, &Url, &[(&str, &str)]) -> Result<Response<'a>>,
    ) -> Result<Response<'a>> {
        if let Some(origin) = self.active.get() {
            return self.authorized(&self.url(origin, tail), &mut send);
        }
        let mut failure = None;
        for origin in &self.origins {
            match self.authorized(&self.url(origin, tail), &mut send) {
                Ok(reply) => {
                    let _ = self.active.set(origin.clone());
                    return Ok(reply);
                }
                Err(e) if e.is::<Denied>() || e.is::<Limited>() => return Err(e),
                // A plain HTTP server cannot complete a TLS handshake.
                Err(e) => failure = Some(e),
            }
        }
        Err(failure.context("no registry address")?)
    }

    /// Send to an address that the registry named. Authorization never goes
    /// to another host.
    pub fn follow(
        &self,
        url: &Url,
        send: &mut impl FnMut(&'a Client, &Url, &[(&str, &str)]) -> Result<Response<'a>>,
    ) -> Result<Response<'a>> {
        if self.active.get() == Some(&url.origin) {
            self.authorized(url, send)
        } else {
            send(self.client, url, &[])
        }
    }

    /// Send again while the registry asks for patience.
    pub fn authorized(
        &self,
        url: &Url,
        send: &mut impl FnMut(&'a Client, &Url, &[(&str, &str)]) -> Result<Response<'a>>,
    ) -> Result<Response<'a>> {
        let mut refusals = Refusals::default();
        loop {
            self.patience.ready()?;
            let reply = self.answered(url, send)?;
            if let Some(reply) = self.patience.check(reply, &mut refusals)? {
                return Ok(reply);
            }
        }
    }

    fn answered(
        &self,
        url: &Url,
        send: &mut impl FnMut(&'a Client, &Url, &[(&str, &str)]) -> Result<Response<'a>>,
    ) -> Result<Response<'a>> {
        let mut header = self.authorization.lock().unwrap().clone();
        for attempt in 0.. {
            let headers: Vec<_> = header
                .iter()
                .map(|h| ("Authorization", h.as_str()))
                .collect();
            let mut reply = send(self.client, url, &headers)?;
            // Credentials answer only the registry itself, not a host that it
            // redirected to.
            if reply.status != 401 || attempt == 2 || *reply.origin() != url.origin {
                return Ok(reply);
            }
            let _ = reply.body(64 * 1024);
            // Another thread may have renewed an expired token meanwhile.
            let mut shared = self.authorization.lock().unwrap();
            if shared.is_some() && *shared != header {
                header = shared.clone();
                continue;
            }
            let scope = format!("repository:{}:{}", self.path, self.actions);
            let credentials = self.credentials.as_ref();
            let answer = auth::answer(self.client, &reply, &scope, credentials, &self.patience)?;
            let Some(answer) = answer else {
                return Ok(reply);
            };
            *shared = Some(answer.clone());
            header = Some(answer);
        }
        unreachable!()
    }

    /// Turn a refused request into an error that names the image.
    pub fn failure(&self, mut reply: Response, what: &str) -> anyhow::Error {
        let body = reply.body(64 * 1024).unwrap_or_default();
        let message = patience::message(&body);
        let name = &self.name;
        match reply.status {
            401 | 403 if self.actions == "pull" => Denied(format!(
                "pull access denied for {name}, repository does not exist or may require a login"
            ))
            .into(),
            401 | 403 => Denied(format!("denied: requested access to {name} is denied")).into(),
            404 => NotFound(format!(
                "{what} of {name} not found: {}",
                if message.is_empty() {
                    "the registry does not know it"
                } else {
                    &message
                }
            ))
            .into(),
            status if message.is_empty() => {
                anyhow::anyhow!("{what} of {name}: registry returned HTTP {status}")
            }
            status => anyhow::anyhow!("{what} of {name}: {message} (HTTP {status})"),
        }
    }

    /// Fetch by tag or digest. The content of a digest is always checked.
    pub fn manifest(&self, reference: &str) -> Result<Manifest> {
        let accept = INDEX
            .iter()
            .chain(&MANIFEST)
            .copied()
            .collect::<Vec<_>>()
            .join(", ");
        let mut reply = self.request(&format!("manifests/{reference}"), |client, url, auth| {
            let mut headers = auth.to_vec();
            headers.push(("Accept", &accept));
            client.get(url, &headers)
        })?;
        if reply.status != 200 {
            return Err(self.failure(reply, &format!("manifest {reference}")));
        }
        let bytes = reply.body(MAX_MANIFEST)?;
        let found = format!("sha256:{}", digest::of(&bytes));
        ensure!(
            !reference.starts_with("sha256:") || reference == found,
            "registry returned different content for {reference}"
        );
        let json: Value = serde_json::from_slice(&bytes).context("invalid image manifest")?;
        // The document's own type wins. Older OCI documents leave it out.
        let kind = json["mediaType"]
            .as_str()
            .or_else(|| reply.header("content-type"))
            .unwrap_or_default();
        let kind = kind.split(';').next().unwrap_or_default().trim().to_owned();
        Ok(Manifest {
            bytes,
            json,
            kind,
            digest: found,
        })
    }

    /// Open a blob for reading, optionally from an offset. The flag tells if
    /// the server honored the offset.
    pub fn blob(&self, digest: &str, offset: u64) -> Result<(Response<'a>, bool)> {
        let range = format!("bytes={offset}-");
        let reply = self.request(&format!("blobs/{digest}"), |client, url, auth| {
            let mut headers = auth.to_vec();
            if offset > 0 {
                headers.push(("Range", &range));
            }
            client.get(url, &headers)
        })?;
        match reply.status {
            200 => Ok((reply, false)),
            206 if reply
                .header("content-range")
                .is_some_and(|v| v.starts_with(&format!("bytes {offset}-"))) =>
            {
                Ok((reply, true))
            }
            206 => bail!("registry returned an unexpected byte range"),
            _ => Err(self.failure(reply, &format!("blob {digest}"))),
        }
    }

    /// Small documents such as an image configuration.
    pub fn small_blob(&self, digest: &str, limit: usize) -> Result<Vec<u8>> {
        let bytes = self.blob(digest, 0)?.0.body(limit)?;
        ensure!(
            digest == format!("sha256:{}", digest::of(&bytes)),
            "registry returned different content for {digest}"
        );
        Ok(bytes)
    }
}
