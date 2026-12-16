//! IPv6 ranges of private networks. Every member also has an IPv4 address,
//! whose place in its subnet decides the place in this range.
use anyhow::{ensure, Context, Result};
use std::{fmt, fs::File, io::Read, net::Ipv6Addr};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Wide {
    pub(crate) gateway: Ipv6Addr,
    pub(crate) prefix: u8,
    /// Only a subnet that was chosen on purpose can have fixed addresses.
    pub(crate) chosen: bool,
}

fn mask(prefix: u8) -> u128 {
    u128::MAX.checked_shl(128 - u32::from(prefix)).unwrap_or(0)
}

impl Wide {
    /// Read `fd00:1::/64` and the address of the bridge in it.
    pub(crate) fn parse(subnet: &str, gateway: &str) -> Result<Self> {
        let parts = subnet.split_once('/').and_then(|(ip, prefix)| {
            let ip: Ipv6Addr = ip.parse().ok()?;
            Some((ip, prefix.parse::<u8>().ok()?))
        });
        let (ip, prefix) = parts.with_context(|| format!("invalid IPv6 subnet {subnet:?}"))?;
        ensure!(
            (8..=120).contains(&prefix),
            "subnet {subnet} needs a prefix from 8 to 120"
        );
        ensure!(
            super::reachable(ip.into()),
            "subnet {subnet} has a special meaning"
        );
        let network = u128::from(ip);
        ensure!(
            network & !mask(prefix) == 0,
            "invalid subnet {subnet}: bits after the prefix are set"
        );
        let gateway = match gateway {
            "" => Ipv6Addr::from(network + 1),
            text => text.parse().context("invalid IPv6 gateway address")?,
        };
        let range = Self {
            gateway,
            prefix,
            chosen: true,
        };
        ensure!(
            u128::from(gateway) & mask(prefix) == network && u128::from(gateway) != network,
            "no matching subnet for the gateway {gateway}"
        );
        Ok(range)
    }

    /// A range of its own from the private part of IPv6, as RFC 4193 asks.
    pub(crate) fn random() -> Result<Self> {
        let mut bytes = [0; 16];
        File::open("/dev/urandom")?.read_exact(&mut bytes[1..8])?;
        bytes[0] = 0xfd;
        bytes[15] = 1;
        Ok(Self {
            gateway: bytes.into(),
            prefix: 64,
            chosen: false,
        })
    }

    fn network(self) -> u128 {
        u128::from(self.gateway) & mask(self.prefix)
    }

    pub(crate) fn contains(self, ip: Ipv6Addr) -> bool {
        u128::from(ip) & mask(self.prefix) == self.network()
    }

    pub(crate) fn overlaps(self, other: Self) -> bool {
        let common = mask(self.prefix.min(other.prefix));
        self.network() & common == other.network() & common
    }

    /// True if a container can have this address.
    pub(crate) fn available(self, ip: Ipv6Addr) -> bool {
        self.contains(ip) && ip != self.gateway && u128::from(ip) != self.network()
    }

    /// The first address from this place on that no one uses.
    pub(crate) fn free(self, place: u32, taken: impl Fn(Ipv6Addr) -> bool) -> Option<Ipv6Addr> {
        let host = !mask(self.prefix);
        (0..=host.min(1 << 16))
            .map(|step| Ipv6Addr::from(self.network() | ((u128::from(place) + step) & host)))
            .find(|ip| self.available(*ip) && !taken(*ip))
    }
}

impl fmt::Display for Wide {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", Ipv6Addr::from(self.network()), self.prefix)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_are_checked_and_printed_as_given() {
        let range = Wide::parse("fd00:1::/64", "").unwrap();
        assert_eq!(range.to_string(), "fd00:1::/64");
        assert_eq!(range.gateway.to_string(), "fd00:1::1");
        assert!(range.overlaps(Wide::parse("fd00::/16", "").unwrap()));
        assert!(!range.overlaps(Wide::parse("fd00:2::/64", "").unwrap()));
        for (subnet, gateway) in [
            ("fd00::1/64", ""),
            ("fd00::/64", "fd01::1"),
            ("fd00::/64", "fd00::"),
            ("fd00::/127", ""),
            ("fe80::/64", ""),
            ("::ffff:10.0.0.0/112", ""),
            ("10.0.0.0/8", ""),
            ("fd00::", ""),
        ] {
            assert!(Wide::parse(subnet, gateway).is_err(), "{subnet} {gateway}");
        }
        let random = Wide::random().unwrap();
        assert_eq!(random.gateway.octets()[0], 0xfd);
        assert!(!random.overlaps(Wide::random().unwrap()));
    }

    #[test]
    fn members_keep_the_place_of_their_other_address() {
        let range = Wide::parse("fd00::/120", "").unwrap();
        let ip = |n: u16| Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, n);
        assert_eq!(range.free(2, |_| false), Some(ip(2)));
        assert_eq!(range.free(2, |other| other == ip(2)), Some(ip(3)));
        // The place can be larger than a small range.
        assert_eq!(range.free(0x100, |_| false), Some(ip(2)));
        assert_eq!(range.free(2, |_| true), None);
    }
}
