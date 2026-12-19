//! Plant one leftover in the container's network namespace, or report what
//! the namespace holds. Built without crates, for a static test binary.
//!
//! plant ITEM: link, address, route, rule, neighbour, qdisc, ipsec,
//! nftables, sysctl, loopback, timewait. Prints "planted ITEM" or the error.
//! plant report: one line per part of the namespace, then "identity" lines
//! that differ between namespaces by nature.
use std::{
    env, fs,
    io::{self, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    os::raw::{c_int, c_void},
};

extern "C" {
    fn socket(domain: c_int, kind: c_int, protocol: c_int) -> c_int;
    fn send(fd: c_int, buffer: *const c_void, size: usize, flags: c_int) -> isize;
    fn recv(fd: c_int, buffer: *mut c_void, size: usize, flags: c_int) -> isize;
    fn close(fd: c_int) -> c_int;
    fn getsockopt(
        fd: c_int,
        level: c_int,
        name: c_int,
        value: *mut c_void,
        size: *mut u32,
    ) -> c_int;
    fn if_nametoindex(name: *const std::os::raw::c_char) -> std::os::raw::c_uint;
}

const AF_NETLINK: c_int = 16;
const SOCK_RAW: c_int = 3;
const NETLINK_ROUTE: c_int = 0;
const NETLINK_XFRM: c_int = 6;
const NETLINK_NETFILTER: c_int = 12;
const REQUEST: u16 = 1;
const ACK: u16 = 4;
const EXCLUSIVE: u16 = 0x200;
const CREATE: u16 = 0x400;
const DUMP: u16 = 0x300;
const NESTED: u16 = 0x8000;

/// Netlink messages of one datagram.
struct Message {
    bytes: Vec<u8>,
    start: usize,
    sequence: u32,
}

impl Message {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            start: 0,
            sequence: 0,
        }
    }

    fn begin(&mut self, kind: u16, flags: u16, header: &[u8]) -> &mut Self {
        self.start = self.bytes.len();
        self.sequence += 1;
        self.bytes.extend([0; 4]);
        self.bytes.extend(kind.to_ne_bytes());
        self.bytes.extend((flags | REQUEST).to_ne_bytes());
        self.bytes.extend(self.sequence.to_ne_bytes());
        self.bytes.extend([0; 4]);
        self.bytes.extend(header);
        self.finish()
    }

    fn finish(&mut self) -> &mut Self {
        self.bytes.resize(self.bytes.len().next_multiple_of(4), 0);
        let len = (self.bytes.len() - self.start) as u32;
        self.bytes[self.start..self.start + 4].copy_from_slice(&len.to_ne_bytes());
        self
    }

    fn put(&mut self, kind: u16, value: &[u8]) -> &mut Self {
        self.bytes.extend((value.len() as u16 + 4).to_ne_bytes());
        self.bytes.extend(kind.to_ne_bytes());
        self.bytes.extend(value);
        self.finish()
    }

    fn text(&mut self, kind: u16, value: &str) -> &mut Self {
        self.put(kind, &[value.as_bytes(), b"\0"].concat())
    }

    fn nest(&mut self, kind: u16, fill: impl FnOnce(&mut Self)) -> &mut Self {
        let at = self.bytes.len();
        self.bytes.extend([0; 2]);
        self.bytes.extend((kind | NESTED).to_ne_bytes());
        fill(self);
        let len = (self.bytes.len() - at) as u16;
        self.bytes[at..at + 2].copy_from_slice(&len.to_ne_bytes());
        self.finish()
    }
}

struct Netlink(c_int);

impl Drop for Netlink {
    fn drop(&mut self) {
        // SAFETY: our own descriptor.
        unsafe { close(self.0) };
    }
}

impl Netlink {
    fn open(protocol: c_int) -> io::Result<Self> {
        // SAFETY: plain system call.
        let fd = unsafe { socket(AF_NETLINK, SOCK_RAW | 0o2000000, protocol) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(fd))
    }

    fn send(&self, message: &Message) -> io::Result<()> {
        // SAFETY: a live buffer of the stated size.
        if unsafe {
            send(
                self.0,
                message.bytes.as_ptr().cast(),
                message.bytes.len(),
                0,
            )
        } < 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Bodies of every message until the end of a dump or an error.
    fn replies(&self) -> io::Result<Vec<(u16, Vec<u8>)>> {
        let mut found = Vec::new();
        let mut buffer = vec![0u8; 65536];
        loop {
            // SAFETY: the kernel writes at most the stated size.
            let size = unsafe { recv(self.0, buffer.as_mut_ptr().cast(), buffer.len(), 0) };
            if size < 0 {
                return Err(io::Error::last_os_error());
            }
            let mut data = &buffer[..size as usize];
            while data.len() >= 16 {
                let len = u32::from_ne_bytes(data[..4].try_into().unwrap()) as usize;
                let kind = u16::from_ne_bytes(data[4..6].try_into().unwrap());
                let body = data[16..len.min(data.len())].to_vec();
                data = data.get(len.next_multiple_of(4)..).unwrap_or_default();
                match kind {
                    3 => return Ok(found),
                    2 => {
                        let code = i32::from_ne_bytes(body[..4].try_into().unwrap());
                        if code != 0 {
                            return Err(io::Error::from_raw_os_error(-code));
                        }
                        return Ok(found);
                    }
                    _ => found.push((kind, body)),
                }
            }
        }
    }

    fn run(protocol: c_int, message: &Message) -> io::Result<()> {
        let socket = Self::open(protocol)?;
        socket.send(message)?;
        socket.replies().map(drop)
    }

    fn dump(protocol: c_int, kind: u16, header: &[u8]) -> io::Result<Vec<(u16, Vec<u8>)>> {
        let socket = Self::open(protocol)?;
        let mut message = Message::new();
        message.begin(kind, DUMP, header);
        socket.send(&message)?;
        socket.replies()
    }
}

fn attributes(mut data: &[u8]) -> Vec<(u16, Vec<u8>)> {
    let mut found = Vec::new();
    while data.len() >= 4 {
        let len = u16::from_ne_bytes(data[..2].try_into().unwrap()) as usize;
        let kind = u16::from_ne_bytes(data[2..4].try_into().unwrap()) & 0x3fff;
        if len < 4 || len > data.len() {
            break;
        }
        found.push((kind, data[4..len].to_vec()));
        data = data.get(len.next_multiple_of(4)..).unwrap_or_default();
    }
    found
}

fn link_header(index: u32) -> [u8; 16] {
    let mut header = [0u8; 16];
    header[4..8].copy_from_slice(&index.to_ne_bytes());
    header
}

/// The number of a device in the calling thread's namespace.
fn index_of(name: &str) -> io::Result<u32> {
    let name = std::ffi::CString::new(name).map_err(io::Error::other)?;
    // SAFETY: a valid C string.
    match unsafe { if_nametoindex(name.as_ptr()) } {
        0 => Err(io::Error::last_os_error()),
        index => Ok(index),
    }
}

pub fn plant(item: &str) -> io::Result<()> {
    let mut m = Message::new();
    match item {
        "link" => {
            m.begin(16, CREATE | EXCLUSIVE | ACK, &link_header(0))
                .text(3, "leftover")
                .nest(18, |m| {
                    m.text(1, "bridge");
                });
            Netlink::run(NETLINK_ROUTE, &m)
        }
        "address" => {
            // ifaddrmsg: family, prefix, flags, scope, index.
            let mut header = vec![2u8, 32, 0, 0];
            header.extend(1u32.to_ne_bytes());
            m.begin(20, CREATE | EXCLUSIVE | ACK, &header)
                .put(1, &[10, 200, 0, 9])
                .put(2, &[10, 200, 0, 9]);
            Netlink::run(NETLINK_ROUTE, &m)
        }
        "route" => {
            // rtmsg: family, dst_len, src_len, tos, table, protocol, scope, type, flags.
            let mut header = vec![2u8, 16, 0, 0, 254, 4, 253, 1];
            header.extend(0u32.to_ne_bytes());
            m.begin(24, CREATE | EXCLUSIVE | ACK, &header)
                .put(1, &[10, 201, 0, 0])
                .put(4, &1u32.to_ne_bytes());
            Netlink::run(NETLINK_ROUTE, &m)
        }
        "rule" => {
            // fib_rule_hdr: family, dst_len, src_len, tos, table, res1, res2, action, flags.
            let mut header = vec![2u8, 0, 0, 0, 100, 0, 0, 1];
            header.extend(0u32.to_ne_bytes());
            m.begin(32, CREATE | EXCLUSIVE | ACK, &header)
                .put(6, &1234u32.to_ne_bytes())
                .put(15, &100u32.to_ne_bytes());
            Netlink::run(NETLINK_ROUTE, &m)
        }
        "neighbour" => {
            m.begin(16, CREATE | EXCLUSIVE | ACK, &link_header(0))
                .text(3, "nb0")
                .nest(18, |m| {
                    m.text(1, "veth");
                    m.nest(2, |m| {
                        m.nest(1, |m| {
                            m.bytes.extend(link_header(0));
                            m.text(3, "nb1");
                        });
                    });
                });
            Netlink::run(NETLINK_ROUTE, &m)?;
            let index = index_of("nb0")?;
            // ndmsg: family, pad, pad, index, state, flags, type.
            let mut header = vec![2u8, 0, 0, 0];
            header.extend((index as i32).to_ne_bytes());
            header.extend(0x80u16.to_ne_bytes());
            header.extend([0u8, 1]);
            let mut n = Message::new();
            n.begin(28, CREATE | EXCLUSIVE | ACK, &header)
                .put(1, &[10, 202, 0, 1])
                .put(2, &[2, 0, 0, 0, 0, 1]);
            Netlink::run(NETLINK_ROUTE, &n)
        }
        "qdisc" => {
            // tcmsg: family, pads, index, handle, parent, info.
            let mut header = vec![0u8; 4];
            header.extend(1i32.to_ne_bytes());
            header.extend(0x0001_0000u32.to_ne_bytes());
            header.extend(u32::MAX.to_ne_bytes());
            header.extend(0u32.to_ne_bytes());
            m.begin(36, CREATE | EXCLUSIVE | ACK, &header)
                .text(1, "pfifo");
            Netlink::run(NETLINK_ROUTE, &m)
        }
        "ipsec" => {
            // xfrm_userpolicy_info: selector (56), lifetime limits (64),
            // current lifetime (32), priority, index, dir, action, flags, share.
            let mut info = vec![0u8; 168];
            info[40..42].copy_from_slice(&2u16.to_ne_bytes());
            for limit in 0..4 {
                let at = 56 + limit * 8;
                info[at..at + 8].copy_from_slice(&u64::MAX.to_ne_bytes());
            }
            info[152..156].copy_from_slice(&7u32.to_ne_bytes());
            info[160] = 1;
            m.begin(0x13, CREATE | EXCLUSIVE | ACK, &info);
            Netlink::run(NETLINK_XFRM, &m)
        }
        "nftables" => {
            // nfgenmsg: family, version, resource id (big endian).
            let subsystem = [0u8, 0, 0, 10];
            m.begin(0x10, 0, &subsystem);
            // NFT_MSG_NEWTABLE is message 0 of nf_tables.
            m.begin(10 << 8, CREATE | ACK, &[2, 0, 0, 0])
                .text(1, "leftover");
            m.begin(0x11, 0, &subsystem);
            Netlink::run(NETLINK_NETFILTER, &m)
        }
        "sysctl" => fs::write("/proc/sys/net/ipv4/ip_default_ttl", "33"),
        "loopback" => {
            m.begin(16, ACK, &link_header(1))
                .put(4, &1500u32.to_ne_bytes());
            Netlink::run(NETLINK_ROUTE, &m)
        }
        "timewait" => {
            let listener = TcpListener::bind("127.0.0.1:0")?;
            let client = TcpStream::connect(listener.local_addr()?)?;
            let (mut server, _) = listener.accept()?;
            // The side that closes first keeps TIME_WAIT.
            client.shutdown(Shutdown::Both)?;
            let mut rest = Vec::new();
            server.read_to_end(&mut rest)?;
            drop(server);
            drop(client);
            Ok(())
        }
        other => Err(io::Error::other(format!("unknown item {other}"))),
    }
}

fn names(entries: &[(u16, Vec<u8>)], header: usize, kind: u16) -> Vec<String> {
    entries
        .iter()
        .flat_map(|(_, body)| attributes(body.get(header..).unwrap_or_default()))
        .filter(|(k, _)| *k == kind)
        .map(|(_, value)| {
            String::from_utf8_lossy(&value)
                .trim_end_matches('\0')
                .to_string()
        })
        .collect()
}

pub fn report() -> io::Result<()> {
    print!("{}", report_text()?);
    Ok(())
}

/// What the namespace holds, one part per line.
pub fn report_text() -> io::Result<String> {
    let mut out = Vec::new();
    let links = Netlink::dump(NETLINK_ROUTE, 18, &[0; 16])?;
    let mut shown = Vec::new();
    for (_, body) in &links {
        let flags = u32::from_ne_bytes(body[8..12].try_into().unwrap());
        let found = attributes(&body[16..]);
        let get = |k| {
            found
                .iter()
                .find(|(kind, _)| *kind == k)
                .map(|(_, v)| v.clone())
        };
        let name = get(3).map_or(String::new(), |v| {
            String::from_utf8_lossy(&v)
                .trim_end_matches('\0')
                .to_string()
        });
        let mtu = get(4).map_or(0, |v| u32::from_ne_bytes(v[..4].try_into().unwrap()));
        if name.starts_with("eth") {
            continue;
        }
        shown.push(format!("{name}/{mtu}/{:x}", flags & 0x1));
    }
    shown.sort();
    writeln!(out, "links: {}", shown.join(" "))?;
    let addresses = Netlink::dump(NETLINK_ROUTE, 22, &[0; 8])?;
    let mut lo: Vec<String> = addresses
        .iter()
        .filter(|(_, body)| u32::from_ne_bytes(body[4..8].try_into().unwrap()) == 1)
        .map(|(_, body)| {
            format!(
                "{:?}",
                attributes(&body[8..]).into_iter().find(|(k, _)| *k == 1)
            )
        })
        .collect();
    lo.sort();
    writeln!(out, "loopback addresses: {}", lo.join(" "))?;
    let mut tables = Vec::new();
    for family in [2u8, 10] {
        let mut header = vec![0u8; 12];
        header[0] = family;
        let routes = Netlink::dump(NETLINK_ROUTE, 26, &header)?;
        let foreign = routes
            .iter()
            .filter(|(_, body)| {
                let oif = attributes(&body[12..]).into_iter().find(|(k, _)| *k == 4);
                oif.is_none_or(|(_, v)| u32::from_ne_bytes(v[..4].try_into().unwrap()) == 1)
            })
            .count();
        let rules = Netlink::dump(NETLINK_ROUTE, 34, &header)?.len();
        tables.push(format!(
            "family {family}: loopback routes {foreign}, rules {rules}"
        ));
    }
    writeln!(out, "routing: {}", tables.join("; "))?;
    // Entries that traffic teaches the kernel come and go; set ones stay.
    let neighbours = Netlink::dump(NETLINK_ROUTE, 30, &[0; 12])?;
    let set = neighbours
        .iter()
        .filter(|(_, body)| body.len() >= 10 && u16::from_ne_bytes([body[8], body[9]]) & 0x80 != 0)
        .count();
    writeln!(out, "set neighbours: {set}")?;
    let qdiscs = Netlink::dump(NETLINK_ROUTE, 38, &[0; 20])?;
    let mut kinds = names(&qdiscs, 20, 1);
    kinds.sort();
    writeln!(out, "qdiscs: {}", kinds.join(" "))?;
    let count = |protocol, kind, header: &[u8]| match Netlink::dump(protocol, kind, header) {
        Ok(list) => list.len().to_string(),
        Err(error) => format!("unavailable ({error})"),
    };
    writeln!(
        out,
        "ipsec policies: {}",
        count(NETLINK_XFRM, 0x15, &[0; 168])
    )?;
    writeln!(
        out,
        "nftables: {}",
        count(NETLINK_NETFILTER, (10 << 8) | 1, &[0; 4])
    )?;
    let ttl = fs::read_to_string("/proc/sys/net/ipv4/ip_default_ttl")?;
    writeln!(out, "ttl: {}", ttl.trim())?;
    let mut sockets = 0;
    for file in ["tcp", "tcp6"] {
        if let Ok(text) = fs::read_to_string(format!("/proc/net/{file}")) {
            sockets += text.lines().skip(1).count();
        }
    }
    writeln!(out, "tcp sockets: {sockets}")?;
    let namespace = fs::read_link("/proc/self/ns/net")?;
    let device = index_of("eth0").unwrap_or(0);
    let mac = fs::read_to_string("/sys/class/net/eth0/address").unwrap_or_default();
    writeln!(
        out,
        "identity: {} {} {device} {}",
        cookie()?,
        namespace.display(),
        mac.trim()
    )?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// The cookie of the namespace, which never repeats while the system runs.
fn cookie() -> io::Result<u64> {
    let socket = Netlink::open(NETLINK_ROUTE)?;
    let mut value = 0u64;
    let mut size = 8u32;
    // SAFETY: SO_NETNS_COOKIE writes eight bytes.
    let done = unsafe { getsockopt(socket.0, 1, 71, (&raw mut value).cast(), &mut size) };
    if done < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(value)
}

fn main() {
    let item = env::args().nth(1).unwrap_or_default();
    if item == "report" {
        if let Err(error) = report() {
            println!("report failed: {error}");
            std::process::exit(1);
        }
        return;
    }
    match plant(&item) {
        Ok(()) => println!("planted {item}"),
        Err(error) => println!("not planted {item}: {error}"),
    }
}
