//! Host ports of published services. Every listening socket on the host is
//! opened here, before the service starts.
use super::{
    address,
    claim::{self, Claim},
    datagram,
    stream::set,
};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fmt, io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    os::fd::{AsRawFd, OwnedFd},
};

pub(crate) const MAX: usize = 1024;
const BACKLOG: i32 = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub(crate) enum Protocol {
    Tcp,
    Udp,
}

impl fmt::Display for Protocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Tcp => "tcp",
            Self::Udp => "udp",
        })
    }
}

/// One container port and where the host should listen for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Request {
    /// None listens on every IPv4 and IPv6 address.
    pub(crate) address: Option<IpAddr>,
    /// Inclusive. The first free port is used, 0 asks the kernel to choose.
    pub(crate) host: (u16, u16),
    pub(crate) target: u16,
    pub(crate) protocol: Protocol,
}

#[derive(Debug)]
pub(crate) struct Bound {
    pub(crate) address: SocketAddr,
    pub(crate) target: u16,
    pub(crate) protocol: Protocol,
    pub(crate) socket: OwnedFd,
    /// Keeps `address` open when that is on another system.
    pub(super) claim: Option<Claim>,
}

/// Where a container port can be reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Assigned {
    pub(crate) host: SocketAddr,
    pub(crate) target: u16,
    pub(crate) protocol: Protocol,
}

impl Bound {
    pub(super) fn assigned(&self) -> Assigned {
        Assigned {
            host: self.address,
            target: self.target,
            protocol: self.protocol,
        }
    }
}

fn listen(address: SocketAddr, protocol: Protocol) -> io::Result<(SocketAddr, OwnedFd)> {
    let (family, v6) = match address {
        SocketAddr::V4(_) => (libc::AF_INET, false),
        SocketAddr::V6(_) => (libc::AF_INET6, true),
    };
    let kind = match protocol {
        Protocol::Tcp => libc::SOCK_STREAM,
        Protocol::Udp => libc::SOCK_DGRAM,
    };
    let socket = address::socket(family, kind, 0)?;
    if v6 {
        // An IPv4 listener on the same port stays possible.
        set(&socket, libc::IPPROTO_IPV6, libc::IPV6_V6ONLY, 1)?;
    }
    if protocol == Protocol::Tcp {
        // Connections of an earlier service may still be closing.
        set(&socket, libc::SOL_SOCKET, libc::SO_REUSEADDR, 1)?;
    }
    address::bind(&socket, address)?;
    match protocol {
        // SAFETY: a bound stream socket.
        Protocol::Tcp => address::check(unsafe { libc::listen(socket.as_raw_fd(), BACKLOG) })?,
        Protocol::Udp => datagram::prepare(&socket, v6)?,
    }
    Ok((address::local(&socket)?, socket))
}

type Opened = (SocketAddr, OwnedFd, Option<Claim>);

/// Listen on one port. Without an address, both families get the same one.
fn attempt(request: &Request, port: u16) -> io::Result<Vec<Opened>> {
    if let Some(hook) = claim::hook() {
        // The registry client runs in the VM. Give fixed IPv4 TCP
        // publications reachable on localhost the same loopback endpoint
        // there, without binding another interface or opening another port.
        let local = request
            .address
            .is_none_or(|ip| ip == Ipv4Addr::LOCALHOST || ip == Ipv4Addr::UNSPECIFIED);
        let inside = if local && request.protocol == Protocol::Tcp && port >= 1024 {
            port
        } else {
            0
        };
        let here = SocketAddr::from((Ipv4Addr::LOCALHOST, inside));
        let (here, socket) = listen(here, request.protocol)?;
        let (there, claim) =
            Claim::open(hook, request.protocol, request.address, port, here.port())?;
        return Ok(vec![(there, socket, Some(claim))]);
    }
    let listen = |ip: IpAddr, port| {
        let (address, socket) = listen(SocketAddr::new(ip, port), request.protocol)?;
        Ok::<_, io::Error>((address, socket, None))
    };
    let Some(ip) = request.address else {
        let first = listen(Ipv4Addr::UNSPECIFIED.into(), port)?;
        return match listen(Ipv6Addr::UNSPECIFIED.into(), first.0.port()) {
            Ok(second) => Ok(vec![first, second]),
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => Err(error),
            // This host has no IPv6.
            Err(_) => Ok(vec![first]),
        };
    };
    Ok(vec![listen(ip, port)?])
}

fn open(request: &Request) -> Result<Vec<Bound>> {
    let (first, last) = request.host;
    // The kernel's choice for IPv4 can be taken for IPv6.
    let tries = if first == 0 {
        vec![0; 16]
    } else {
        (first..=last).collect()
    };
    let mut failure = None;
    for port in tries {
        match attempt(request, port) {
            Ok(sockets) => {
                let bound = sockets.into_iter().map(|(address, socket, claim)| Bound {
                    address,
                    target: request.target,
                    protocol: request.protocol,
                    socket,
                    claim,
                });
                return Ok(bound.collect());
            }
            Err(error) => {
                let taken = error.kind() == io::ErrorKind::AddrInUse;
                failure = Some(error);
                if !taken {
                    break;
                }
            }
        }
    }
    let error = failure.context("empty host port range")?;
    let ip = request.address.unwrap_or(Ipv4Addr::UNSPECIFIED.into());
    let ports = match request.host {
        (0, _) => "any port".to_owned(),
        (first, last) if first == last => SocketAddr::new(ip, first).to_string(),
        (first, last) => format!("{}-{last}", SocketAddr::new(ip, first)),
    };
    let reason = match error.kind() {
        io::ErrorKind::AddrInUse => "port is already allocated".to_owned(),
        io::ErrorKind::PermissionDenied => "this account cannot use low host ports. Choose a port from 1024 or lower net.ipv4.ip_unprivileged_port_start".to_owned(),
        io::ErrorKind::AddrNotAvailable => format!("this host does not have the address {ip}"),
        _ => return Err(error).with_context(|| format!("Bind for {ports} failed")),
    };
    Err(Refused(format!("Bind for {ports} failed: {reason}")).into())
}

/// A start that failed for a reason which its caller can fix.
#[derive(Debug)]
pub(crate) struct Refused(pub(crate) String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

/// Open every requested host port, or none. Fixed ports come first, so a
/// port that the kernel chooses cannot take one of them.
pub(crate) fn bind(requests: &[Request]) -> Result<Vec<Vec<Bound>>> {
    ensure!(requests.len() <= MAX, "at most {MAX} published ports");
    let order = |request: &Request| match request.host {
        (0, _) => 2,
        (first, last) => u8::from(first != last),
    };
    let mut pending: Vec<_> = requests.iter().enumerate().collect();
    pending.sort_by_key(|(_, request)| order(request));
    let mut bound = Vec::new();
    for (index, request) in pending {
        bound.push((index, open(request)?));
    }
    bound.sort_by_key(|(index, _)| *index);
    Ok(bound.into_iter().map(|(_, sockets)| sockets).collect())
}

fn number(text: &str) -> Result<u16> {
    ensure!(
        !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()),
        "invalid port {text:?}"
    );
    text.parse()
        .with_context(|| format!("invalid port {text:?}"))
}

/// `80` or `8000-8010`, both ends included.
pub(crate) fn range(text: &str) -> Result<(u16, u16)> {
    let (first, last) = text.split_once('-').unwrap_or((text, text));
    let (first, last) = (number(first)?, number(last)?);
    ensure!(
        first == last || (first != 0 && first < last),
        "invalid port range {text:?}"
    );
    Ok((first, last))
}

/// A container port such as `80`, `80/tcp` or `53/udp`.
pub(crate) fn service(text: &str) -> Result<(u16, Protocol)> {
    let (ports, protocol) = services(text)?;
    ensure!(
        ports.0 == ports.1,
        "expected one container port, got {text:?}"
    );
    Ok((ports.0, protocol))
}

/// One or several container ports such as `80` or `8000-8010/udp`.
pub(crate) fn services(text: &str) -> Result<((u16, u16), Protocol)> {
    let (ports, protocol) = text.split_once('/').unwrap_or((text, "tcp"));
    let protocol = match protocol {
        "tcp" => Protocol::Tcp,
        "udp" => Protocol::Udp,
        "sctp" => bail!("SCTP ports cannot be published"),
        _ => bail!("unknown protocol {protocol:?}"),
    };
    let ports = range(ports)?;
    ensure!(ports.0 != 0, "container port 0 does not exist");
    Ok((ports, protocol))
}

/// Read `[[IP:][HOST[-HOST]]:]PORT[-PORT][/PROTOCOL]`. A missing address
/// stays on this machine, unlike with Docker.
pub(crate) fn parse(text: &str) -> Result<Vec<Request>> {
    let wrong = || format!("invalid port mapping {text:?}, expected [[IP:]HOST:]PORT[/udp]");
    let (head, target) = match text.rsplit_once(':') {
        Some((head, target)) => (Some(head), target),
        None => (None, text),
    };
    let (address, host) = match head {
        None => (None, ""),
        Some(head) => match head.rsplit_once(':') {
            Some((address, host)) => (Some(address), host),
            None => (None, head),
        },
    };
    let address = match address {
        None => Ipv4Addr::LOCALHOST.into(),
        Some(text) => match text.strip_prefix('[').and_then(|t| t.strip_suffix(']')) {
            Some(v6) => IpAddr::V6(v6.parse().with_context(wrong)?),
            None => IpAddr::V4(text.parse().with_context(wrong)?),
        },
    };
    let ((first, last), protocol) = services(target).with_context(wrong)?;
    let host = match host {
        "" => (0, 0),
        host => range(host).with_context(wrong)?,
    };
    let request = |host, target| Request {
        address: Some(address),
        host,
        target,
        protocol,
    };
    let count = last - first;
    if count == 0 {
        return Ok(vec![request(host, first)]);
    }
    ensure!(
        host == (0, 0) || host.1 - host.0 == count,
        "{text:?} has host and container ranges of different sizes"
    );
    Ok((0..=count)
        .map(|n| match host.0 {
            0 => request((0, 0), first + n),
            host => request((host + n, host + n), first + n),
        })
        .collect())
}
