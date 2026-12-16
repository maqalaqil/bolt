//! DNS settings of a new container, as in `docker run --dns`.
use crate::{
    network::{Dns, Mode},
    runtime::Job,
};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::net::IpAddr;

const MAX_SERVERS: usize = 3;
/// The C library reads this many search domains and bytes per line.
const MAX_WORDS: usize = 32;
const MAX_LINE: usize = 1024;

fn words(host: &Value, key: &str) -> Result<Vec<String>> {
    let list = match &host[key] {
        Value::Null => return Ok(Vec::new()),
        list => list.as_array(),
    };
    let list = list.with_context(|| format!("{key} must be a list"))?;
    let word = |value: &Value| {
        let text = value.as_str().filter(|text| {
            // Each entry becomes one word of a line in resolv.conf.
            !text.is_empty() && text.bytes().all(|b| b.is_ascii_graphic() && b != b'#')
        });
        let text = text.with_context(|| format!("invalid {key} entry {value}"))?;
        Ok(text.to_owned())
    };
    let list: Vec<String> = list.iter().map(word).collect::<Result<_>>()?;
    let size: usize = list.iter().map(|word| word.len() + 1).sum();
    ensure!(
        list.len() <= MAX_WORDS && size <= MAX_LINE,
        "too many {key} entries"
    );
    Ok(list)
}

/// Queries leave from the host, so a container must never choose a server
/// that only the host itself can reach.
fn server(text: &str) -> Result<IpAddr> {
    let ip: IpAddr = text
        .parse()
        .with_context(|| format!("invalid DNS server address {text:?}"))?;
    let ip = ip.to_canonical();
    let reachable = match ip {
        IpAddr::V4(ip) => crate::network::routable(ip),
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
}

/// `--add-host NAME:ADDRESS`. Docker's clients turn `NAME=ADDRESS` into this.
fn entry(text: &str) -> Result<(String, Option<IpAddr>)> {
    let parts = text.split_once(':').filter(|(name, _)| {
        // Each entry becomes one line of /etc/hosts.
        !name.is_empty() && name.len() <= 253 && name.bytes().all(|b| b.is_ascii_graphic())
    });
    let (name, address) = parts
        .filter(|(name, _)| !name.contains('#'))
        .with_context(|| format!("bad format for add-host: {text:?}"))?;
    if address == "host-gateway" {
        return Ok((name.to_owned(), None));
    }
    let bare = address.strip_prefix('[').and_then(|v| v.strip_suffix(']'));
    let address = bare.unwrap_or(address).parse();
    let address = address.with_context(|| format!("invalid IP address in add-host: {text:?}"))?;
    Ok((name.to_owned(), Some(address)))
}

fn domain(body: &Value) -> Result<String> {
    let name = match &body["Domainname"] {
        Value::Null => return Ok(String::new()),
        name => name.as_str().context("Domainname must be a string")?,
    };
    // The kernel keeps at most 64 bytes.
    let valid = |b: u8| b.is_ascii_alphanumeric() || b"-_.".contains(&b);
    ensure!(
        name.len() <= 64 && name.bytes().all(valid),
        "invalid domain name {name:?}"
    );
    Ok(name.to_owned())
}

/// Read names and servers from a create request.
pub(super) fn configure(body: &Value, mode: &mut Mode) -> Result<()> {
    let host = &body["HostConfig"];
    let hosts = words(host, "ExtraHosts")?;
    let servers = words(host, "Dns")?;
    ensure!(
        servers.len() <= MAX_SERVERS,
        "at most {MAX_SERVERS} DNS servers"
    );
    let on_host = mode.on_host();
    let servers: Result<Vec<IpAddr>> = servers
        .iter()
        .map(|text| match text.parse() {
            // On the host's network, its loopback is the container's own.
            Ok(ip) if on_host => Ok(ip),
            _ => server(text),
        })
        .collect();
    let dns = Dns {
        servers: servers?,
        search: words(host, "DnsSearch")?,
        options: words(host, "DnsOptions")?,
        hosts: hosts
            .iter()
            .map(|text| entry(text))
            .collect::<Result<_>>()?,
        domain: domain(body)?,
    };
    if dns == Dns::default() {
        return Ok(());
    }
    let resolves = mode.api_network().is_some() || mode.shared().is_some();
    ensure!(
        resolves || (dns.servers.is_empty() && dns.search.is_empty() && dns.options.is_empty()),
        "DNS settings need a bridge network or the host's"
    );
    ensure!(
        resolves || dns.hosts.iter().all(|(_, address)| address.is_some()),
        "host-gateway needs a bridge network"
    );
    mode.set_dns(dns);
    Ok(())
}

pub(super) fn servers(job: &Job) -> Vec<String> {
    let servers = &job.network.dns().servers;
    servers.iter().map(IpAddr::to_string).collect()
}

pub(super) fn added(job: &Job) -> Option<Vec<String>> {
    let hosts = &job.network.dns().hosts;
    let text = |(name, address): &(String, Option<IpAddr>)| match address {
        Some(address) => format!("{name}:{address}"),
        None => format!("{name}:host-gateway"),
    };
    (!hosts.is_empty()).then(|| hosts.iter().map(text).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn servers_that_only_the_host_can_reach_are_refused() {
        for good in ["9.9.9.9", "10.0.0.2", "172.20.0.5", "2620:fe::fe"] {
            assert!(server(good).is_ok(), "{good}");
        }
        for bad in [
            "127.0.0.1",
            "127.0.0.53",
            "0.0.0.0",
            "224.0.0.251",
            "::1",
            "::",
            "::ffff:127.0.0.1",
            "::127.0.0.1",
            "fe80::1",
            "fe80::1%eth0",
            "dns.test",
            "9.9.9.9:53",
        ] {
            assert!(server(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn entries_cannot_add_lines_to_resolv_conf() {
        let read = |list: Value| words(&json!({"DnsSearch": list}), "DnsSearch");
        assert_eq!(read(Value::Null).unwrap(), Vec::<String>::new());
        assert_eq!(read(json!(["a.test", "."])).unwrap(), ["a.test", "."]);
        for bad in [
            json!(["a\nnameserver 1.1.1.1"]),
            json!(["a b"]),
            json!([""]),
            json!(["#"]),
            json!([1]),
            json!("a.test"),
            json!(vec!["a"; 33]),
        ] {
            assert!(read(bad.clone()).is_err(), "{bad}");
        }
        for host in [
            json!({"DnsOptions": ["ndots:2"]}),
            json!({"ExtraHosts": ["up:host-gateway"]}),
        ] {
            let body = json!({"HostConfig": host});
            assert!(configure(&body, &mut Mode::default()).is_err(), "{body}");
        }
        assert!(configure(&json!({}), &mut Mode::default()).is_ok());
    }

    #[test]
    fn added_hosts_have_a_name_and_an_address() {
        let v6: IpAddr = "2001:db8::1".parse().unwrap();
        for text in ["db:2001:db8::1", "db:[2001:db8::1]"] {
            assert_eq!(entry(text).unwrap(), ("db".to_owned(), Some(v6)));
        }
        assert_eq!(entry("up:host-gateway").unwrap(), ("up".to_owned(), None));
        for bad in [
            "db",
            ":10.0.0.1",
            "db:",
            "db:name",
            "a#b:10.0.0.1",
            "a\nb:10.0.0.1",
        ] {
            assert!(entry(bad).is_err(), "{bad}");
        }
        assert!(domain(&json!({"Domainname":"a b"})).is_err());
        assert_eq!(domain(&json!({"Domainname":"a.test"})).unwrap(), "a.test");
    }
}
