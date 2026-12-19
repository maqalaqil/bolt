//! Everything that a container could leave in its network namespace, read
//! from inside it.
use super::dump::{canonical, selected, table, Entry};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
};

// rtnetlink message types and the sizes of their fixed headers.
const GETLINK: (u16, usize) = (libc::RTM_GETLINK, 16);
const GETADDR: (u16, usize) = (libc::RTM_GETADDR, 8);
const GETROUTE: (u16, usize) = (libc::RTM_GETROUTE, 12);
const GETRULE: (u16, usize) = (libc::RTM_GETRULE, 12);
const GETNEIGH: (u16, usize) = (libc::RTM_GETNEIGH, 12);
const GETQDISC: (u16, usize) = (libc::RTM_GETQDISC, 20);
const GETNETCONF: (u16, usize) = (libc::RTM_GETNETCONF, 4);

// Link attributes that describe the link, not what it has carried.
const IFLA_ADDRESS: u16 = 1;
const IFLA_BROADCAST: u16 = 2;
const IFLA_IFNAME: u16 = 3;
const IFLA_MTU: u16 = 4;
const IFLA_QDISC: u16 = 6;
const IFLA_TXQLEN: u16 = 13;
const IFLA_LINKINFO: u16 = 18;
const IFLA_GROUP: u16 = 27;
const IFLA_PROMISCUITY: u16 = 30;
const IFLA_ALT_IFNAME: u16 = 53;
const LINK_KEPT: [u16; 10] = [
    IFLA_ADDRESS,
    IFLA_BROADCAST,
    IFLA_IFNAME,
    IFLA_MTU,
    IFLA_QDISC,
    IFLA_TXQLEN,
    IFLA_LINKINFO,
    IFLA_GROUP,
    IFLA_PROMISCUITY,
    IFLA_ALT_IFNAME,
];
const IFA_CACHEINFO: u16 = 6;
const RTA_CACHEINFO: u16 = 12;
const RTA_EXPIRES: u16 = 23;
const TCA_KIND: u16 = 1;

// XFRM: states and policies.
const NETLINK_XFRM: i32 = 6;
const XFRM_MSG_GETSA: u16 = 0x12;
const XFRM_MSG_GETPOLICY: u16 = 0x15;
// nf_tables: tables of every family.
const NFT_MSG_GETTABLE: u16 = (10 << 8) | 1;

/// The parts of a network namespace that a container could change.
#[derive(Debug, Default, PartialEq, Eq, Clone)]
pub(super) struct State {
    pub(super) links: BTreeSet<Vec<u8>>,
    pub(super) addresses: BTreeSet<Vec<u8>>,
    pub(super) routes: BTreeSet<Vec<u8>>,
    pub(super) rules: BTreeSet<Vec<u8>>,
    pub(super) neighbours: BTreeSet<Vec<u8>>,
    pub(super) qdiscs: BTreeSet<Vec<u8>>,
    pub(super) netconf: BTreeSet<Vec<u8>>,
    pub(super) ipsec: usize,
    pub(super) nftables: usize,
    /// Files of /proc/net that list per-namespace objects, by line count.
    pub(super) lists: BTreeMap<String, usize>,
    /// Counters of sockets in use in this namespace.
    pub(super) sockets: BTreeMap<String, String>,
    /// Every readable file below /proc/sys/net.
    pub(super) settings: BTreeMap<String, String>,
}

/// The fixed header of an rtnetlink dump request for one family.
fn request(size: usize, family: u8) -> Vec<u8> {
    let mut header = vec![0u8; size];
    header[0] = family;
    header
}

fn route_table((kind, size): (u16, usize), family: u8) -> io::Result<Vec<Entry>> {
    table(libc::NETLINK_ROUTE, kind, &request(size, family))
}

fn set(entries: Vec<Entry>, convert: impl Fn(&[u8]) -> Vec<u8>) -> BTreeSet<Vec<u8>> {
    entries.iter().map(|(_, body)| convert(body)).collect()
}

/// Lists in /proc/net with one object per line after a header. Missing
/// files belong to kernel parts that are not loaded.
const LISTS: [&str; 18] = [
    "tcp",
    "tcp6",
    "udp",
    "udp6",
    "udplite",
    "udplite6",
    "raw",
    "raw6",
    "icmp",
    "icmp6",
    "unix",
    "packet",
    "netlink",
    "igmp",
    "igmp6",
    "mcfilter",
    "mcfilter6",
    "anycast6",
];
/// Lists without a header line.
const BARE: [&str; 4] = ["igmp6", "mcfilter6", "anycast6", "ip_tables_names"];
/// More lists that are empty unless something was set up.
const MORE: [&str; 6] = [
    "ip_tables_names",
    "ip6_tables_names",
    "arp_tables_names",
    "nf_conntrack",
    "ip_vs",
    "pfkey",
];

impl State {
    /// Read the state of the calling thread's network namespace.
    pub(super) fn read() -> io::Result<Self> {
        let unspec = libc::AF_UNSPEC as u8;
        let mut state = Self {
            links: set(route_table(GETLINK, unspec)?, |b| {
                selected(b, GETLINK.1, &LINK_KEPT)
            }),
            addresses: set(route_table(GETADDR, unspec)?, |b| {
                canonical(b, GETADDR.1, &[IFA_CACHEINFO])
            }),
            routes: BTreeSet::new(),
            rules: BTreeSet::new(),
            neighbours: set(route_table(GETNEIGH, unspec)?, |b| {
                canonical(b, GETNEIGH.1, &[])
            }),
            qdiscs: set(route_table(GETQDISC, unspec)?, |b| {
                selected(b, GETQDISC.1, &[TCA_KIND])
            }),
            netconf: set(route_table(GETNETCONF, unspec)?, |b| canonical(b, 4, &[])),
            ipsec: table(NETLINK_XFRM, XFRM_MSG_GETSA, &[0; 64])?.len()
                + table(NETLINK_XFRM, XFRM_MSG_GETPOLICY, &[0; 64])?.len(),
            nftables: table(libc::NETLINK_NETFILTER, NFT_MSG_GETTABLE, &[0; 4])?.len(),
            lists: BTreeMap::new(),
            sockets: BTreeMap::new(),
            settings: BTreeMap::new(),
        };
        // Routes and rules of every table, by family.
        for family in [libc::AF_INET as u8, libc::AF_INET6 as u8] {
            let routes = route_table(GETROUTE, family)?;
            state.routes.extend(set(routes, |b| {
                canonical(b, GETROUTE.1, &[RTA_CACHEINFO, RTA_EXPIRES])
            }));
            state.rules.extend(set(route_table(GETRULE, family)?, |b| {
                canonical(b, GETRULE.1, &[])
            }));
        }
        for name in LISTS.iter().chain(&MORE) {
            if let Some(count) = lines(&format!("/proc/thread-self/net/{name}"), name) {
                state.lists.insert(name.to_string(), count);
            }
        }
        state.sockets = sockets();
        settings(Path::new("/proc/sys/net"), &mut state.settings);
        Ok(state)
    }

    /// Leave out what differs between two namespaces that were just made.
    pub(super) fn without(&mut self, volatile: &BTreeSet<String>) {
        self.settings.retain(|name, _| !volatile.contains(name));
    }

    /// Names of the settings that differ between two states.
    pub(super) fn differing_settings(&self, other: &Self) -> BTreeSet<String> {
        let names = self.settings.keys().chain(other.settings.keys());
        names
            .filter(|name| self.settings.get(*name) != other.settings.get(*name))
            .cloned()
            .collect()
    }

    /// The first part that differs from `fresh`, to say why a namespace was
    /// dropped.
    pub(super) fn difference(&self, fresh: &Self) -> Option<String> {
        if self.settings != fresh.settings {
            let names = self.differing_settings(fresh);
            let names: Vec<&str> = names.iter().take(3).map(String::as_str).collect();
            return Some(format!("net.* settings: {}", names.join(", ")));
        }
        self.part(fresh).map(str::to_owned)
    }

    fn part(&self, fresh: &Self) -> Option<&'static str> {
        let parts: [(&str, bool); 13] = [
            ("links", self.links != fresh.links),
            ("addresses", self.addresses != fresh.addresses),
            ("routes", self.routes != fresh.routes),
            ("rules", self.rules != fresh.rules),
            ("neighbours", self.neighbours != fresh.neighbours),
            ("queueing disciplines", self.qdiscs != fresh.qdiscs),
            ("device settings", self.netconf != fresh.netconf),
            ("IPsec", self.ipsec != fresh.ipsec),
            ("nftables", self.nftables != fresh.nftables),
            ("objects in /proc/net", self.lists != fresh.lists),
            ("sockets", self.sockets != fresh.sockets),
            ("net.* settings", self.settings != fresh.settings),
            ("anything", self != fresh),
        ];
        parts
            .into_iter()
            .find(|(_, differs)| *differs)
            .map(|(name, _)| name)
    }
}

/// Objects listed in a /proc/net file, or None if the file does not exist.
fn lines(path: &str, name: &str) -> Option<usize> {
    let text = fs::read_to_string(path).ok()?;
    let count = text.lines().filter(|line| !line.trim().is_empty()).count();
    let header = usize::from(!BARE.contains(&name) && !name.ends_with("_names"));
    Some(count.saturating_sub(header))
}

/// The per-namespace counters of sockstat and sockstat6: sockets in use,
/// orphans, TIME_WAIT and fragments. Memory and allocation counters belong
/// to the whole system and are left out.
fn sockets() -> BTreeMap<String, String> {
    let mut found = BTreeMap::new();
    for file in ["sockstat", "sockstat6"] {
        let Ok(text) = fs::read_to_string(format!("/proc/thread-self/net/{file}")) else {
            continue;
        };
        for line in text.lines() {
            let Some((protocol, values)) = line.split_once(':') else {
                continue;
            };
            if protocol == "sockets" {
                continue;
            }
            let words: Vec<&str> = values.split_whitespace().collect();
            for pair in words.chunks(2) {
                if let [name @ ("inuse" | "orphan" | "tw"), value] = pair {
                    found.insert(format!("{file}/{protocol}/{name}"), value.to_string());
                }
            }
        }
    }
    found
}

/// Read every readable file below a directory of /proc/sys/net.
fn settings(directory: &Path, found: &mut BTreeMap<String, String>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            settings(&path, found);
        } else if let Ok(value) = fs::read_to_string(&path) {
            found.insert(path.to_string_lossy().into_owned(), value);
        }
    }
}
