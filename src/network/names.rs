//! The service names of one network, and those of other networks that only
//! some of its members may resolve.
use std::{
    collections::{BTreeMap, HashMap},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
};

/// Docker Desktop's names for the machine that runs the containers.
const HOST_NAMES: [&str; 2] = ["host.docker.internal", "gateway.docker.internal"];

type Table = BTreeMap<String, Vec<Ipv4Addr>>;

#[derive(Default)]
pub(super) struct Names {
    shared: Table,
    /// Names of the other networks of one member.
    private: HashMap<Ipv4Addr, Table>,
    /// Names that one member chose for others.
    links: HashMap<Ipv4Addr, Table>,
    /// Where one member's questions about outside names go.
    servers: HashMap<Ipv4Addr, Arc<[SocketAddr]>>,
    /// The IPv6 address of members who have one.
    wide: HashMap<Ipv4Addr, Ipv6Addr>,
    /// The address that leads to the host.
    host: Vec<Ipv4Addr>,
}

fn replace(table: &mut Table, owner: Ipv4Addr, names: Vec<String>) {
    table.retain(|_, addresses| {
        addresses.retain(|address| *address != owner);
        !addresses.is_empty()
    });
    for name in names {
        table.entry(name).or_default().push(owner);
    }
}

impl Names {
    pub(super) fn new(names: impl IntoIterator<Item = (String, Ipv4Addr)>) -> Self {
        let shared = names
            .into_iter()
            .map(|(name, address)| (name.to_ascii_lowercase(), vec![address]));
        Self {
            shared: shared.collect(),
            ..Self::default()
        }
    }

    pub(super) fn with_host(mut self, address: Option<Ipv4Addr>) -> Self {
        self.host.extend(address);
        self
    }

    /// Replace all names of one address, for everyone or for one viewer.
    pub(super) fn set(&mut self, address: Ipv4Addr, names: Vec<String>, viewer: Option<Ipv4Addr>) {
        match viewer {
            None => replace(&mut self.shared, address, names),
            Some(viewer) => replace(self.private.entry(viewer).or_default(), address, names),
        }
    }

    /// Member addresses are unique among the networks of one server.
    pub(super) fn widen(&mut self, address: Ipv4Addr, wide: Option<Ipv6Addr>) {
        match wide {
            Some(wide) => self.wide.insert(address, wide),
            None => self.wide.remove(&address),
        };
    }

    pub(super) fn wide(&self, address: &Ipv4Addr) -> Option<Ipv6Addr> {
        self.wide.get(address).copied()
    }

    pub(super) fn link(&mut self, address: Ipv4Addr, names: Vec<String>, viewer: Ipv4Addr) {
        replace(self.links.entry(viewer).or_default(), address, names);
    }

    pub(super) fn serve(&mut self, member: Ipv4Addr, servers: Vec<IpAddr>) {
        let servers = servers.into_iter().map(|ip| SocketAddr::new(ip, 53));
        self.servers.insert(member, servers.collect());
    }

    pub(super) fn servers(&self, client: IpAddr) -> Option<Arc<[SocketAddr]>> {
        match client {
            IpAddr::V4(client) => self.servers.get(&client).cloned(),
            IpAddr::V6(_) => None,
        }
    }

    /// A member keeps only the names of this network.
    pub(super) fn blind(&mut self, viewer: Ipv4Addr) {
        self.private.remove(&viewer);
        self.links.remove(&viewer);
        self.servers.remove(&viewer);
    }

    /// Several containers can share a name.
    pub(super) fn find(&self, name: &str, client: Ipv4Addr) -> Option<&[Ipv4Addr]> {
        let links = self.links.get(&client).and_then(|table| table.get(name));
        let found = links
            .or_else(|| self.shared.get(name))
            .or_else(|| self.private.get(&client)?.get(name));
        if found.is_none() && HOST_NAMES.contains(&name) {
            return Some(self.host.as_slice()).filter(|host| !host.is_empty());
        }
        found.map(Vec::as_slice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_other_networks_are_visible_to_their_members_only() {
        let ip = |n| Ipv4Addr::new(172, 17, 0, n);
        let far = Ipv4Addr::new(172, 18, 0, 2);
        let mut names = Names::default();
        names.set(ip(2), vec!["web".into()], None);
        names.set(ip(3), vec!["web".into(), "api".into()], None);
        names.set(far, vec!["db".into(), "api".into()], Some(ip(2)));
        assert_eq!(names.find("web", ip(9)).unwrap(), [ip(2), ip(3)]);
        assert_eq!(names.find("db", ip(2)).unwrap(), [far]);
        assert_eq!(names.find("db", ip(3)), None);
        // This network's own names come first.
        assert_eq!(names.find("api", ip(2)).unwrap(), [ip(3)]);
        names.set(ip(3), Vec::new(), None);
        assert_eq!(names.find("api", ip(2)).unwrap(), [far]);
        names.set(far, Vec::new(), Some(ip(2)));
        assert_eq!(names.find("db", ip(2)), None);
        names.set(far, vec!["db".into()], Some(ip(2)));
        names.blind(ip(2));
        assert_eq!(names.find("db", ip(2)), None);
    }

    #[test]
    fn links_come_first_and_the_host_last() {
        let ip = |n| Ipv4Addr::new(172, 17, 0, n);
        let host = "host.docker.internal";
        let mut names = Names::default().with_host(Some(ip(1)));
        names.set(ip(2), vec!["db".into()], None);
        names.link(ip(3), vec!["db".into(), "store".into()], ip(9));
        assert_eq!(names.find("db", ip(9)).unwrap(), [ip(3)]);
        assert_eq!(names.find("db", ip(8)).unwrap(), [ip(2)]);
        assert_eq!(names.find("store", ip(8)), None);
        assert_eq!(names.find(host, ip(8)).unwrap(), [ip(1)]);
        names.link(ip(4), vec![host.into()], ip(9));
        assert_eq!(names.find(host, ip(9)).unwrap(), [ip(4)]);
        names.serve(ip(9), vec![IpAddr::from([9, 9, 9, 9])]);
        assert!(names.servers(ip(8).into()).is_none());
        let servers = names.servers(ip(9).into()).unwrap();
        assert_eq!(servers[0].to_string(), "9.9.9.9:53");
        names.blind(ip(9));
        assert!(names.servers(ip(9).into()).is_none());
        assert_eq!(names.find("store", ip(9)), None);
        assert_eq!(Names::default().find(host, ip(9)), None);
    }
}
