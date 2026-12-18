//! The host's resolver settings. Only outbound networks use them.
use super::host::{self, Host};
use std::{
    fs,
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV6},
    sync::Mutex,
    time::SystemTime,
};

const HOST_FILE: &str = "/etc/resolv.conf";
/// systemd-resolved lists here the servers that its local stub asks.
const STUB_FILE: &str = "/run/systemd/resolve/resolv.conf";
const STUB: IpAddr = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 53));
const MAX_SERVERS: usize = 3;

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
    pub(super) host: Host,
    current: Mutex<([Option<SystemTime>; 2], Config)>,
    fixed: bool,
}

impl Upstream {
    pub(super) fn new(host: Host) -> Self {
        Self {
            host,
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
            host: Host::start().unwrap(),
            current: Mutex::new(([None; 2], config)),
            fixed: true,
        }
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

    /// An unconnected host socket that can reach this server.
    pub(super) fn socket(
        &self,
        server: SocketAddr,
        tcp: bool,
    ) -> std::io::Result<std::os::fd::OwnedFd> {
        let kind = if tcp { host::TCP } else { host::UDP };
        self.host
            .socket(if server.is_ipv6() { kind.v6() } else { kind })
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
        let empty = Config::parse("");
        assert!(empty.servers.is_empty());
        assert_eq!(empty.render([10, 0, 2, 1].into()), "nameserver 10.0.2.1\n");
    }
}
