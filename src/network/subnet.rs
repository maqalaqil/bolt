//! Address ranges of private networks.
use super::wide::Wide;
use anyhow::{ensure, Context, Result};
use std::{
    collections::BTreeMap,
    fmt, fs,
    net::{Ipv4Addr, Ipv6Addr},
};

/// An IPv4 range and the address of the bridge in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Subnet {
    pub(crate) gateway: Ipv4Addr,
    pub(crate) prefix: u8,
}

/// Native project networks. Each has a network namespace of its own, so all
/// of them can use the same range.
pub(crate) const NATIVE: Subnet = Subnet {
    gateway: Ipv4Addr::new(10, 0, 2, 1),
    prefix: 24,
};

/// A range as it appears in a routing table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Range {
    pub(crate) network: u32,
    pub(crate) mask: u32,
}

impl Range {
    /// Read `172.28.0.0/16`. Bits after the prefix have to be zero.
    pub(crate) fn parse(text: &str) -> Result<Self> {
        let parts = text.split_once('/').and_then(|(ip, prefix)| {
            let ip: Ipv4Addr = ip.parse().ok()?;
            let prefix: u8 = prefix.parse().ok()?;
            (prefix <= 32).then_some((ip, prefix))
        });
        let (ip, prefix) = parts.with_context(|| format!("invalid IPv4 subnet {text:?}"))?;
        let gateway = ip;
        let range = Subnet { gateway, prefix }.range();
        ensure!(
            u32::from(ip) == range.network,
            "invalid subnet {text}: it should be {range}"
        );
        Ok(range)
    }

    pub(crate) fn prefix(self) -> u8 {
        self.mask.leading_ones() as u8
    }

    pub(crate) fn contains(self, address: Ipv4Addr) -> bool {
        u32::from(address) & self.mask == self.network
    }

    fn within(self, other: Self) -> bool {
        self.mask >= other.mask && self.overlaps(other)
    }

    fn overlaps(self, other: Self) -> bool {
        let common = self.mask & other.mask;
        self.network & common == other.network & common
    }
}

impl fmt::Display for Range {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", Ipv4Addr::from(self.network), self.prefix())
    }
}

/// The addresses of one network, as its creator chose them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Addresses {
    pub(crate) subnet: Subnet,
    /// Containers without an address of their own get one from here.
    pub(crate) pool: Option<Range>,
    /// Addresses of other devices, which no container may take.
    pub(crate) reserved: BTreeMap<String, Ipv4Addr>,
    /// Only a subnet that was chosen on purpose can have fixed addresses.
    pub(crate) chosen: bool,
    /// The same members can also have IPv6 addresses.
    pub(crate) wide: Option<Wide>,
}

impl Addresses {
    pub(crate) fn automatic(subnet: Subnet) -> Self {
        Self {
            subnet,
            pool: None,
            reserved: BTreeMap::new(),
            chosen: false,
            wide: None,
        }
    }

    pub(crate) fn with(self, wide: Option<Wide>) -> Self {
        Self { wide, ..self }
    }

    /// The free IPv6 address that belongs to this one.
    pub(crate) fn wide_for(
        &self,
        ip: Ipv4Addr,
        taken: impl Fn(Ipv6Addr) -> bool,
    ) -> Option<Ipv6Addr> {
        let place = u32::from(ip) - self.subnet.range().network;
        self.wide?.free(place, taken)
    }

    pub(crate) fn chosen(
        range: Range,
        pool: Option<Range>,
        gateway: Option<Ipv4Addr>,
        reserved: BTreeMap<String, Ipv4Addr>,
    ) -> Result<Self> {
        ensure!(
            (8..=30).contains(&range.prefix()),
            "subnet {range} needs a prefix from 8 to 30"
        );
        ensure!(
            pool.is_none_or(|pool| pool.within(range)),
            "no matching subnet for the IP range"
        );
        let inside = |ip: &Ipv4Addr| range.contains(*ip);
        ensure!(
            gateway.iter().chain(reserved.values()).all(inside),
            "no matching subnet for a gateway or auxiliary address"
        );
        // Docker's bridge takes the first address of the range.
        let first = pool.map_or(range.network, |pool| pool.network);
        let first = Ipv4Addr::from(first.max(range.network + 1));
        let subnet = Subnet {
            gateway: gateway.unwrap_or(first),
            prefix: range.prefix(),
        };
        ensure!(
            subnet.usable(subnet.gateway) && !reserved.values().any(|ip| *ip == subnet.gateway),
            "the gateway address {} is not free",
            subnet.gateway
        );
        Ok(Self {
            subnet,
            pool,
            reserved,
            chosen: true,
            wide: None,
        })
    }

    /// The lowest address that no one uses.
    pub(crate) fn free(&self, taken: impl Fn(Ipv4Addr) -> bool) -> Option<Ipv4Addr> {
        let Range { network, mask } = self.pool.unwrap_or(self.subnet.range());
        (network..=network | !mask)
            .map(Ipv4Addr::from)
            .find(|ip| self.available(*ip) && !taken(*ip))
    }

    pub(crate) fn available(&self, ip: Ipv4Addr) -> bool {
        self.subnet.usable(ip)
            && ip != self.subnet.gateway
            && !self.reserved.values().any(|other| *other == ip)
    }
}

impl Subnet {
    pub(crate) fn overlaps(self, other: Self) -> bool {
        self.range().overlaps(other.range())
    }

    /// Neither the network's own address nor its broadcast address.
    fn usable(self, ip: Ipv4Addr) -> bool {
        let Range { network, mask } = self.range();
        self.contains(ip) && u32::from(ip) != network && u32::from(ip) != network | !mask
    }

    pub(crate) fn range(self) -> Range {
        let mask = u32::MAX
            .checked_shl(32 - u32::from(self.prefix))
            .unwrap_or(0);
        Range {
            network: u32::from(self.gateway) & mask,
            mask,
        }
    }

    pub(crate) fn contains(self, address: Ipv4Addr) -> bool {
        self.range().contains(address)
    }
}

impl fmt::Display for Subnet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.range().fmt(f)
    }
}

/// Networks that this host already reaches, from `/proc/net/route`.
fn routes(table: &str) -> Vec<Range> {
    let field = |text: Option<&str>| {
        let value = u32::from_str_radix(text?, 16).ok()?;
        Some(u32::from_be_bytes(value.to_ne_bytes()))
    };
    let rows = table.lines().skip(1).filter_map(|line| {
        let mut fields = line.split_ascii_whitespace();
        let network = field(fields.nth(1))?;
        let mask = field(fields.nth(5))?;
        Some(Range { network, mask })
    });
    // A default route covers every address and says nothing about this host.
    rows.filter(|range| range.mask != 0).collect()
}

/// Docker's order: 172.17 to 172.31 with 16 bits, then 192.168 with 20.
fn pool() -> impl Iterator<Item = Subnet> {
    let large = (17..=31).map(|n| Subnet {
        gateway: Ipv4Addr::new(172, n, 0, 1),
        prefix: 16,
    });
    let small = (0..=240).step_by(16).map(|n| Subnet {
        gateway: Ipv4Addr::new(192, 168, n, 1),
        prefix: 20,
    });
    large.chain(small)
}

fn choose(used: &[Range]) -> Option<Subnet> {
    pool().find(|subnet| !used.iter().any(|range| range.overlaps(subnet.range())))
}

/// Find a range that neither this host nor another network uses.
pub(crate) fn free(networks: impl Iterator<Item = Subnet>) -> Result<Subnet> {
    let table = fs::read_to_string("/proc/net/route").unwrap_or_default();
    let mut used = routes(&table);
    used.extend(networks.map(Subnet::range));
    choose(&used).context("no free subnet, remove an unused network first")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_ranges_avoid_the_routes_of_the_host() {
        let hex = |ip: [u8; 4]| format!("{:08X}", u32::from_ne_bytes(ip));
        let row = |ip, mask| {
            format!(
                "eth0\t{}\t00000000\t0001\t0\t0\t0\t{}\t0\t0\t0\n",
                hex(ip),
                hex(mask)
            )
        };
        let table = format!(
            "Iface\tDestination\n{}{}{}",
            row([0; 4], [0; 4]),
            row([172, 17, 0, 0], [255, 255, 0, 0]),
            row([172, 18, 5, 0], [255, 255, 255, 0])
        );
        let used = routes(&table);
        assert_eq!(used.len(), 2);
        let found = choose(&used).unwrap();
        assert_eq!(found.to_string(), "172.19.0.0/16");
        // A wide private route, as VPNs add, leaves the smaller ranges.
        let vpn = Range {
            network: 172 << 24 | 16 << 16,
            mask: 0xfff0_0000,
        };
        assert_eq!(choose(&[vpn]).unwrap().to_string(), "192.168.0.0/20");
        let all: Vec<Range> = pool().map(Subnet::range).collect();
        assert_eq!(choose(&all), None);
    }

    #[test]
    fn containers_never_get_an_address_with_another_use() {
        let range = |text| Range::parse(text).unwrap();
        let aux = BTreeMap::from([("nas".to_owned(), Ipv4Addr::new(192, 168, 7, 11))]);
        let gateway = Some(Ipv4Addr::new(192, 168, 7, 10));
        let small = Addresses::chosen(range("192.168.7.8/29"), None, gateway, aux).unwrap();
        assert_eq!(small.subnet.to_string(), "192.168.7.8/29");
        let mut taken = Vec::new();
        while let Some(ip) = small.free(|ip| taken.contains(&ip)) {
            taken.push(ip);
        }
        let last: Vec<u8> = taken.iter().map(|ip| ip.octets()[3]).collect();
        assert_eq!(last, [9, 12, 13, 14]);
        assert!(small.subnet.contains(Ipv4Addr::new(192, 168, 7, 15)));
        assert!(!small.subnet.contains(Ipv4Addr::new(192, 168, 7, 16)));
    }

    #[test]
    fn ranges_follow_dockers_rules() {
        let range = |text| Range::parse(text).unwrap();
        let none = BTreeMap::new;
        let pool = Some(range("172.28.5.0/24"));
        let net = Addresses::chosen(range("172.28.0.0/16"), pool, None, none()).unwrap();
        assert_eq!(net.subnet.gateway, Ipv4Addr::new(172, 28, 5, 0));
        assert_eq!(net.free(|_| false), Some(Ipv4Addr::new(172, 28, 5, 1)));
        assert!(net.available(Ipv4Addr::new(172, 28, 200, 1)));
        let plain = Addresses::chosen(range("172.28.0.0/16"), None, None, none()).unwrap();
        assert_eq!(plain.subnet.gateway, Ipv4Addr::new(172, 28, 0, 1));
        for bad in [
            "172.28.5.1/16",
            "172.28.0.0",
            "172.28.0.0/33",
            "fd00::/64",
            "/8",
        ] {
            assert!(Range::parse(bad).is_err(), "{bad}");
        }
        let outside = Some(range("172.30.0.0/24"));
        assert!(Addresses::chosen(range("172.28.0.0/16"), outside, None, none()).is_err());
        assert!(Addresses::chosen(range("10.0.0.0/31"), None, None, none()).is_err());
        let wide = Some(range("172.0.0.0/8"));
        assert!(Addresses::chosen(range("172.28.0.0/16"), wide, None, none()).is_err());
        let end = Some(Ipv4Addr::new(172, 28, 255, 255));
        assert!(Addresses::chosen(range("172.28.0.0/16"), None, end, none()).is_err());
    }
}
