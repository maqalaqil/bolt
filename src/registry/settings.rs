//! Registry settings of this account, read anew for every pull or push so an
//! edit applies at once. The file uses the keys of Docker's daemon.json.
use super::http::{Origin, Url};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    env, fs, io,
    net::IpAddr,
    path::{Path, PathBuf},
};

const MAX_FILE: u64 = 256 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Proxies {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_proxy: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub https_proxy: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_proxy: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct File {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub insecure_registries: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub registry_mirrors: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub certificates: Vec<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxies: Option<Proxies>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Network(IpAddr, u8);

impl Network {
    fn parse(text: &str) -> Option<Self> {
        let (address, bits) = text.split_once('/')?;
        let address: IpAddr = address.parse().ok()?;
        let bits = bits.parse().ok()?;
        let widest = if address.is_ipv4() { 32 } else { 128 };
        (bits <= widest).then_some(Self(address, bits))
    }

    fn contains(&self, address: IpAddr) -> bool {
        let number = |a: IpAddr| match a {
            IpAddr::V4(a) => (u128::from(u32::from(a)) << 96, true),
            IpAddr::V6(a) => (u128::from(a), false),
        };
        let ((own, v4), (other, other_v4)) = (number(self.0), number(address));
        v4 == other_v4
            && own.checked_shr(128 - u32::from(self.1)).unwrap_or_default()
                == other
                    .checked_shr(128 - u32::from(self.1))
                    .unwrap_or_default()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Proxy {
    pub origin: Origin,
    credentials: Option<String>,
}

impl Proxy {
    pub fn parse(text: &str) -> Result<Self> {
        let full = if text.contains("://") {
            text.to_owned()
        } else {
            format!("http://{text}")
        };
        let (scheme, rest) = full.split_once("://").context("invalid proxy address")?;
        ensure!(
            matches!(scheme, "http" | "https"),
            "unsupported proxy type {scheme:?}, use an http:// or https:// proxy"
        );
        let authority = rest.split('/').next().unwrap_or_default();
        let (credentials, authority) = match authority.rsplit_once('@') {
            Some((user, host)) => (Some(percent_decode(user)?), host),
            None => (None, authority),
        };
        let mut origin = Origin::parse(scheme == "https", authority)?;
        if !authority.trim_end_matches(']').contains(':') && scheme == "http" {
            origin.port = 80;
        }
        Ok(Self {
            origin,
            credentials: credentials.map(|c| if c.contains(':') { c } else { format!("{c}:") }),
        })
    }

    /// A complete header line, or nothing.
    pub fn header(&self) -> String {
        match &self.credentials {
            Some(pair) => format!(
                "Proxy-Authorization: Basic {}\r\n",
                super::base64::encode(pair.as_bytes())
            ),
            None => String::new(),
        }
    }
}

fn percent_decode(text: &str) -> Result<String> {
    let mut bytes = Vec::new();
    let mut rest = text.bytes();
    while let Some(b) = rest.next() {
        if b != b'%' {
            bytes.push(b);
            continue;
        }
        let digits = [rest.next(), rest.next()];
        let [Some(a), Some(b)] = digits else {
            bail!("invalid escape in proxy credentials");
        };
        let pair = [a, b];
        bytes.push(
            u8::from_str_radix(std::str::from_utf8(&pair)?, 16)
                .context("invalid escape in proxy credentials")?,
        );
    }
    let text = String::from_utf8(bytes)?;
    ensure!(
        !text.contains(|c: char| c.is_control()),
        "invalid proxy credentials"
    );
    Ok(text)
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Settings {
    directory: Option<PathBuf>,
    insecure: Vec<String>,
    networks: Vec<Network>,
    mirrors: Vec<Url>,
    certificates: Vec<PathBuf>,
    http_proxy: Option<Proxy>,
    https_proxy: Option<Proxy>,
    no_proxy: Vec<String>,
}

/// `$XDG_CONFIG_HOME/bolt` or `~/.config/bolt`.
pub(crate) fn directory() -> Option<PathBuf> {
    let set = |name| env::var_os(name).filter(|v| !v.is_empty());
    set("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| Some(PathBuf::from(set("HOME")?).join(".config")))
        .map(|path| path.join("bolt"))
}

pub(crate) fn read_file(directory: &Path) -> Result<File> {
    let path = directory.join("daemon.json");
    let meta = match fs::metadata(&path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(File::default()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    ensure!(
        meta.is_file() && meta.len() <= MAX_FILE,
        "{} must be a regular file of at most 256 KiB",
        path.display()
    );
    let text = fs::read_to_string(&path)?;
    if text.trim().is_empty() {
        return Ok(File::default());
    }
    serde_json::from_str(&text).with_context(|| format!("invalid settings in {}", path.display()))
}

impl Settings {
    pub fn load() -> Result<Self> {
        let directory = directory();
        let file = match &directory {
            Some(directory) => read_file(directory)?,
            None => File::default(),
        };
        let mut settings = Self::from_file(&file)?;
        settings.directory = directory;
        if file.proxies.is_none() {
            let variable = |names: [&str; 2]| {
                names
                    .iter()
                    .find_map(|name| env::var(name).ok().filter(|v| !v.trim().is_empty()))
            };
            settings.set_proxies(&Proxies {
                http_proxy: variable(["http_proxy", "HTTP_PROXY"]),
                https_proxy: variable(["https_proxy", "HTTPS_PROXY"]),
                no_proxy: variable(["no_proxy", "NO_PROXY"]),
            })?;
        }
        Ok(settings)
    }

    pub fn from_file(file: &File) -> Result<Self> {
        let mut settings = Self {
            certificates: file.certificates.clone(),
            ..Self::default()
        };
        for entry in &file.insecure_registries {
            if let Some(network) = Network::parse(entry) {
                settings.networks.push(network);
                continue;
            }
            Origin::parse(true, entry)
                .with_context(|| format!("invalid insecure registry {entry:?}"))?;
            settings.insecure.push(entry.to_ascii_lowercase());
        }
        for mirror in &file.registry_mirrors {
            settings.mirrors.push(
                Url::parse(mirror)
                    .with_context(|| format!("invalid registry mirror {mirror:?}"))?,
            );
        }
        for path in &file.certificates {
            ensure!(path.is_absolute(), "certificate paths must be absolute");
        }
        if let Some(proxies) = &file.proxies {
            settings.set_proxies(proxies)?;
        }
        Ok(settings)
    }

    fn set_proxies(&mut self, proxies: &Proxies) -> Result<()> {
        let parse = |value: &Option<String>| {
            value
                .as_deref()
                .filter(|v| !v.is_empty())
                .map(|v| Proxy::parse(v).context("invalid proxy setting"))
                .transpose()
        };
        self.http_proxy = parse(&proxies.http_proxy)?;
        self.https_proxy = parse(&proxies.https_proxy)?;
        self.no_proxy = proxies
            .no_proxy
            .iter()
            .flat_map(|list| list.split(','))
            .map(|entry| entry.trim().to_ascii_lowercase())
            .filter(|entry| !entry.is_empty())
            .collect();
        Ok(())
    }

    pub fn mirrors(&self) -> &[Url] {
        &self.mirrors
    }

    pub fn certificates(&self) -> &[PathBuf] {
        &self.certificates
    }

    pub fn certificate_directories(&self, origin: &Origin) -> Vec<PathBuf> {
        let mut names = vec![format!("{}:{}", origin.host, origin.port)];
        if origin.port == 443 {
            names.insert(0, origin.host.clone());
        }
        self.directory
            .iter()
            .cloned()
            .chain([PathBuf::from("/etc/docker")])
            .flat_map(|root| {
                names
                    .iter()
                    .map(move |name| root.join("certs.d").join(name))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// May this registry use an unverified certificate or plain HTTP? As in
    /// Docker, one on this machine always may.
    pub fn insecure(&self, origin: &Origin) -> bool {
        if is_local(&origin.host) {
            return true;
        }
        let address = origin.host.parse::<IpAddr>().ok();
        let host = match address {
            Some(IpAddr::V6(address)) => format!("[{address}]"),
            _ => origin.host.clone(),
        };
        self.insecure
            .iter()
            .any(|entry| *entry == host || *entry == format!("{host}:{}", origin.port))
            || address.is_some_and(|a| self.networks.iter().any(|n| n.contains(a)))
    }

    /// For addresses that are not registries. Their certificates always count.
    pub fn only_verified(self) -> Self {
        Self {
            insecure: Vec::new(),
            networks: Vec::new(),
            ..self
        }
    }

    pub fn proxy(&self, origin: &Origin) -> Result<Option<Proxy>> {
        let proxy = if origin.secure {
            &self.https_proxy
        } else {
            &self.http_proxy
        };
        if proxy.is_none() || is_local(&origin.host) || self.direct(origin) {
            return Ok(None);
        }
        Ok(proxy.clone())
    }

    fn direct(&self, origin: &Origin) -> bool {
        let address = origin.host.parse::<IpAddr>().ok();
        self.no_proxy.iter().any(|entry| {
            if entry == "*" {
                return true;
            }
            if let (Some(network), Some(address)) = (Network::parse(entry), address) {
                return network.contains(address);
            }
            let name = match entry.rsplit_once(':') {
                Some((name, port)) if port.parse::<u16>().is_ok() && !name.contains(':') => {
                    if port.parse() != Ok(origin.port) {
                        return false;
                    }
                    name
                }
                _ => entry,
            };
            let name = name.trim_start_matches("*");
            match name.strip_prefix('.') {
                Some(_) => origin.host.ends_with(name),
                None => {
                    origin.host == name
                        || origin
                            .host
                            .strip_suffix(name)
                            .is_some_and(|rest| rest.ends_with('.'))
                }
            }
        })
    }
}

// The HTTP transport pins these names to loopback, including with a proxy
// configured. Never classify a DNS-resolved registry by its suffix alone.
pub(super) fn localhost_alias(host: &str) -> bool {
    host.ends_with(".localhost") && host.split('.').all(|part| !part.is_empty())
}

pub(crate) fn is_local(host: &str) -> bool {
    localhost_alias(host)
        || host == "localhost"
        || host.parse::<IpAddr>().is_ok_and(|a| a.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin(text: &str) -> Origin {
        Origin::parse(true, text).unwrap()
    }

    #[test]
    fn only_listed_and_local_registries_are_insecure() -> Result<()> {
        let settings = Settings::from_file(&serde_json::from_str(
            r#"{"insecure-registries":["Registry.lan:5000","plain.lan","10.0.0.0/8","fd00::/8"]}"#,
        )?)?;
        for host in [
            "localhost:5000",
            "127.0.0.9",
            "registry.localhost:4566",
            "[::1]:5000",
            "registry.lan:5000",
            "plain.lan",
            "plain.lan:8443",
            "10.1.2.3:5000",
            "[fd00::1]:5000",
        ] {
            assert!(settings.insecure(&origin(host)), "{host}");
        }
        for host in [
            "registry.lan",
            "registry.lan:5001",
            "a.plain.lan",
            "11.0.0.1",
            "registry.localhost.example",
            "notlocalhost",
            ".localhost",
            "registry-1.docker.io",
        ] {
            assert!(!settings.insecure(&origin(host)), "{host}");
        }
        for bad in [
            r#"{"insecure-registries":["https://a"]}"#,
            r#"{"registry-mirrors":["mirror.lan"]}"#,
            r#"{"certificates":["ca.pem"]}"#,
        ] {
            assert!(Settings::from_file(&serde_json::from_str(bad)?).is_err());
        }
        assert!(serde_json::from_str::<File>(r#"{"insecure-registry":[]}"#).is_err());
        Ok(())
    }

    #[test]
    fn proxies_skip_excluded_and_local_hosts() -> Result<()> {
        let settings = Settings::from_file(&serde_json::from_str(
            r#"{"proxies":{"https-proxy":"http://us%40er:p%3Aw@proxy.lan:3128",
               "no-proxy":"corp.lan, .only.lan,10.0.0.0/8,host.lan:5000"}}"#,
        )?)?;
        for (host, direct) in [
            ("example.com", false),
            ("corp.lan", true),
            ("a.corp.lan", true),
            ("notcorp.lan", false),
            ("only.lan", false),
            ("a.only.lan", true),
            ("10.2.3.4:5000", true),
            ("host.lan:5000", true),
            ("host.lan", false),
            ("localhost:5000", true),
            ("registry.localhost:4566", true),
            ("registry.localhost.example", false),
        ] {
            assert_eq!(settings.proxy(&origin(host))?.is_none(), direct, "{host}");
        }
        assert!(settings
            .proxy(&Origin::parse(false, "example.com")?)?
            .is_none());
        let proxy = settings.proxy(&origin("example.com"))?.unwrap();
        assert_eq!(proxy.origin.authority(), "proxy.lan:3128");
        assert_eq!(
            proxy.header(),
            "Proxy-Authorization: Basic dXNAZXI6cDp3\r\n"
        );
        assert!(Proxy::parse("socks5://proxy").is_err());
        assert_eq!(Proxy::parse("proxy.lan")?.origin.port, 80);
        Ok(())
    }
}
