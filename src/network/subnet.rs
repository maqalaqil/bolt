//! Address ranges of private networks.
use anyhow::{Context, Result};
use std::{fmt, fs, net::Ipv4Addr};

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
    fn overlaps(self, other: Self) -> bool {
        let common = self.mask & other.mask;
        self.network & common == other.network & common
    }
}

impl Subnet {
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
        let Range { network, mask } = self.range();
        u32::from(address) & mask == network
    }

    /// Addresses for containers, lowest first.
    pub(crate) fn members(self) -> impl Iterator<Item = Ipv4Addr> {
        let Range { network, mask } = self.range();
        (network + 1..network | !mask)
            .map(Ipv4Addr::from)
            .filter(move |ip| *ip != self.gateway)
    }
}

impl fmt::Display for Subnet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let network = Ipv4Addr::from(self.range().network);
        write!(f, "{network}/{}", self.prefix)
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
    fn members_exclude_the_bridge_and_both_ends() {
        let small = Subnet {
            gateway: Ipv4Addr::new(192, 168, 7, 10),
            prefix: 29,
        };
        assert_eq!(small.to_string(), "192.168.7.8/29");
        let members: Vec<u8> = small.members().map(|ip| ip.octets()[3]).collect();
        assert_eq!(members, [9, 11, 12, 13, 14]);
        assert!(small.contains(Ipv4Addr::new(192, 168, 7, 15)));
        assert!(!small.contains(Ipv4Addr::new(192, 168, 7, 16)));
    }
}
