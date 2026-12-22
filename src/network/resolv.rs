//! The host's resolver settings. Only outbound networks use them.
use super::{
    address,
    host::{self, Host},
    subnet::Subnet,
};
use anyhow::{ensure, Context};
use std::{
    fs,
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV6},
    sync::Mutex,
    time::SystemTime,
};

pub(super) const HOST_FILE: &str = "/etc/resolv.conf";
/// systemd-resolved lists here the servers that its local stub asks.
const STUB_FILE: &str = "/run/systemd/resolve/resolv.conf";
const STUB: IpAddr = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 53));
const MAX_SERVERS: usize = 3;

/// A container's own DNS settings, which replace those of the host.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Dns {
    pub(crate) servers: Vec<IpAddr>,
    /// A single dot stands for no search domains.
    pub(crate) search: Vec<String>,
    pub(crate) options: Vec<String>,
    /// Entries of /etc/hosts.
    pub(crate) hosts: Vec<super::hosts::Entry>,
    /// The rest of the container's own full name.
    pub(crate) domain: String,
}

impl Dns {
    /// Only a container explicitly sharing the host network can select
    /// loopback or link-local servers. Canonicalize mapped IPv4 first.
    pub(crate) fn parse_servers(entries: &[String], on_host: bool) -> anyhow::Result<Vec<IpAddr>> {
        ensure!(
            entries.len() <= MAX_SERVERS,
            "at most {MAX_SERVERS} DNS servers"
        );
        entries
            .iter()
            .map(|text| {
                let ip: IpAddr = text
                    .parse()
                    .with_context(|| format!("invalid DNS server address {text:?}"))?;
                if on_host {
                    return Ok(ip);
                }
                let ip = ip.to_canonical();
                let reachable = match ip {
                    IpAddr::V4(ip) => super::packet::routable(ip) && !ip.is_link_local(),
                    IpAddr::V6(ip) => {
                        !(ip.is_loopback()
                            || ip.is_unspecified()
                            || ip.is_multicast()
                            || ip.is_unicast_link_local()
                            || ip.to_ipv4().is_some())
                    }
                };
                ensure!(reachable, "containers cannot reach the DNS server {text}");
                Ok(ip)
            })
            .collect()
    }

    /// The kernel keeps at most 64 bytes. The name also goes in /etc/hosts.
    pub(crate) fn domain_name(name: &str) -> anyhow::Result<String> {
        let valid = |b: u8| b.is_ascii_alphanumeric() || b"-_.".contains(&b);
        anyhow::ensure!(
            name.len() <= 64 && name.bytes().all(valid),
            "invalid domain name {name:?}"
        );
        Ok(name.to_owned())
    }

    /// API and Compose entries each occupy one word on a generated line.
    pub(crate) fn check_words(key: &str, words: &[String]) -> anyhow::Result<()> {
        let size: usize = words.iter().map(|word| word.len() + 1).sum();
        anyhow::ensure!(words.len() <= 32 && size <= 1024, "too many {key} entries");
        for word in words {
            anyhow::ensure!(
                !word.is_empty() && word.bytes().all(|b| b.is_ascii_graphic() && b != b'#'),
                "invalid {key} entry {word:?}"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Config {
    pub(super) servers: Vec<SocketAddr>,
    search: Option<String>,
    options: Option<String>,
}

impl Config {
    pub(super) fn host() -> Self {
        let read = |path| Self::parse(&fs::read_to_string(path).unwrap_or_default());
        read(HOST_FILE).past_stub(|| read(STUB_FILE))
    }

    pub(super) fn adjust(mut self, dns: &Dns) -> Self {
        if !dns.search.is_empty() {
            let domains = dns.search.iter().filter(|domain| *domain != ".");
            let domains: Vec<&str> = domains.map(String::as_str).collect();
            self.search = Some(domains.join(" ")).filter(|text| !text.is_empty());
        }
        if !dns.options.is_empty() {
            self.options = Some(dns.options.join(" "));
        }
        self
    }

    /// Skip systemd's stub if it has just one server to ask. With several,
    /// only the stub knows which of them answers for which domain.
    fn past_stub(self, behind: impl FnOnce() -> Self) -> Self {
        let is_stub = |s: &SocketAddr| s.ip() == STUB;
        if self.servers.len() != 1 || !self.servers.iter().all(is_stub) {
            return self;
        }
        match behind().servers {
            servers if servers.len() == 1 => Self { servers, ..self },
            _ => self,
        }
    }

    fn parse(text: &str) -> Self {
        let mut config = Self::default();
        for line in text.lines() {
            let mut words = line.split_ascii_whitespace();
            let key = words.next().unwrap_or_default();
            let rest = || words.clone().collect::<Vec<_>>().join(" ");
            match key {
                "nameserver" if config.servers.len() < MAX_SERVERS => {
                    config.servers.extend(words.next().and_then(server));
                }
                // The last line wins, as in the C library.
                "search" | "domain" => config.search = Some(rest()),
                "options" => config.options = Some(rest()),
                _ => (),
            }
        }
        config
    }

    /// Write a container's file. Its queries go to the project's own server.
    pub(super) fn render(&self, server: Ipv4Addr) -> String {
        let mut text = format!("nameserver {server}\n");
        // Try a service's short name before the host's search domains.
        let mut options = self.options.clone().unwrap_or_default();
        if self.search.is_some() && !options.contains("ndots:") {
            options = format!("{options} ndots:0").trim_start().to_owned();
        }
        for (key, value) in [("search", &self.search), ("options", &Some(options))] {
            if let Some(value) = value.as_ref().filter(|value| !value.is_empty()) {
                text.push_str(&format!("{key} {value}\n"));
            }
        }
        text
    }
}

/// The host's file with a container's own settings in place of its lines.
pub(super) fn merge(file: &str, dns: &Dns) -> String {
    if *dns == Dns::default() {
        return file.to_owned();
    }
    let config = Config::parse(file).adjust(dns);
    let mut text = String::new();
    if dns.servers.is_empty() {
        let servers = file
            .lines()
            .filter(|l| l.trim_start().starts_with("nameserver"));
        servers.for_each(|line| text.push_str(&format!("{line}\n")));
    }
    for server in &dns.servers {
        text.push_str(&format!("nameserver {server}\n"));
    }
    for (key, value) in [("search", &config.search), ("options", &config.options)] {
        if let Some(value) = value.as_ref().filter(|value| !value.is_empty()) {
            text.push_str(&format!("{key} {value}\n"));
        }
    }
    text
}

fn server(text: &str) -> Option<SocketAddr> {
    if let Some((address, zone)) = text.split_once('%') {
        let scope = super::netlink::index(zone).ok()?;
        return Some(SocketAddrV6::new(address.parse().ok()?, 53, 0, scope).into());
    }
    let address: IpAddr = text.parse().ok()?;
    Some(SocketAddr::new(address, 53))
}

/// Follow changes of the host's file, for example after joining a VPN.
pub(super) struct Upstream {
    /// An internal network has no way out.
    host: Option<Host>,
    /// Servers on the network itself are not reachable from the host.
    inside: Option<Subnet>,
    current: Mutex<([Option<SystemTime>; 2], Config)>,
    fixed: bool,
}

impl Upstream {
    pub(super) fn new(host: Option<Host>, inside: Subnet) -> Self {
        Self {
            host,
            inside: Some(inside),
            current: Mutex::default(),
            fixed: false,
        }
    }

    #[cfg(test)]
    pub(super) fn fixed(servers: Vec<SocketAddr>) -> Self {
        let config = Config {
            servers,
            ..Config::default()
        };
        Self {
            host: Some(Host::start().unwrap()),
            inside: None,
            current: Mutex::new(([None; 2], config)),
            fixed: true,
        }
    }

    pub(super) fn outbound(&self) -> bool {
        self.host.is_some()
    }

    pub(super) fn servers(&self) -> Vec<SocketAddr> {
        let mut current = self.current.lock().unwrap();
        if !self.fixed {
            let changed = [HOST_FILE, STUB_FILE]
                .map(|path| fs::metadata(path).and_then(|m| m.modified()).ok());
            if changed[0].is_none() || changed != current.0 {
                *current = (changed, Config::host());
            }
        }
        current.1.servers.clone()
    }

    /// An unconnected socket that can reach this server.
    pub(super) fn socket(
        &self,
        server: SocketAddr,
        tcp: bool,
    ) -> std::io::Result<std::os::fd::OwnedFd> {
        if let (IpAddr::V4(ip), Some(subnet)) = (server.ip(), self.inside) {
            if subnet.contains(ip) {
                let kind = if tcp {
                    libc::SOCK_STREAM
                } else {
                    libc::SOCK_DGRAM
                };
                return address::socket(libc::AF_INET, kind, 0);
            }
        }
        let host = self.host.as_ref();
        let host = host.ok_or_else(|| std::io::Error::from_raw_os_error(libc::ENETUNREACH))?;
        let kind = if tcp { host::TCP } else { host::UDP };
        host.socket(if server.is_ipv6() { kind.v6() } else { kind })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_settings_are_bounded_and_point_at_the_private_server() {
        let config = Config::parse(
            "# note\nnameserver 127.0.0.53\nnameserver bad\nnameserver ::1\nnameserver 9.9.9.9\nnameserver 1.1.1.1\ndomain old\nsearch a.test  b.test\noptions edns0\nsortlist x\n",
        );
        let servers: Vec<_> = config.servers.iter().map(ToString::to_string).collect();
        assert_eq!(servers, ["127.0.0.53:53", "[::1]:53", "9.9.9.9:53"]);
        assert_eq!(
            config.render([10, 0, 2, 1].into()),
            "nameserver 10.0.2.1\nsearch a.test b.test\noptions edns0 ndots:0\n"
        );
        let stub = || Config::parse("nameserver 127.0.0.53\nsearch a.test\n");
        let one = stub().past_stub(|| Config::parse("nameserver 9.9.9.9\nsearch b.test\n"));
        assert_eq!(one.servers[0].to_string(), "9.9.9.9:53");
        assert_eq!(one.search.as_deref(), Some("a.test"));
        for several in ["", "nameserver 9.9.9.9\nnameserver 10.0.0.1\n"] {
            assert_eq!(stub().past_stub(|| Config::parse(several)), stub());
        }
        let own = Dns {
            search: vec!["x.test".into(), "y.test".into()],
            options: vec!["timeout:1".into(), "ndots:2".into()],
            ..Dns::default()
        };
        let text = stub().adjust(&own).render([10, 0, 2, 1].into());
        assert_eq!(
            text,
            "nameserver 10.0.2.1\nsearch x.test y.test\noptions timeout:1 ndots:2\n"
        );
        let own = Dns {
            search: vec![".".into()],
            ..Dns::default()
        };
        let text = stub().adjust(&own).render([10, 0, 2, 1].into());
        assert_eq!(text, "nameserver 10.0.2.1\n");
        let file = "# note\nnameserver 127.0.0.53\nsearch a.test\noptions edns0\n";
        assert_eq!(merge(file, &Dns::default()), file);
        let own = Dns {
            search: vec!["x.test".into()],
            ..Dns::default()
        };
        let merged = "nameserver 127.0.0.53\nsearch x.test\noptions edns0\n";
        assert_eq!(merge(file, &own), merged);
        let own = Dns {
            servers: vec![[9, 9, 9, 9].into()],
            ..Dns::default()
        };
        let merged = "nameserver 9.9.9.9\nsearch a.test\noptions edns0\n";
        assert_eq!(merge(file, &own), merged);
        let empty = Config::parse("");
        assert!(empty.servers.is_empty());
        assert_eq!(empty.render([10, 0, 2, 1].into()), "nameserver 10.0.2.1\n");
    }
}
