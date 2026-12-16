//! The service names of one network, and those of other networks that only
//! some of its members may resolve.
use std::{
    collections::{BTreeMap, HashMap},
    net::Ipv4Addr,
};

#[derive(Default)]
pub(super) struct Names {
    shared: BTreeMap<String, Vec<Ipv4Addr>>,
    /// Names of the other networks of one member.
    private: HashMap<Ipv4Addr, BTreeMap<String, Vec<Ipv4Addr>>>,
}

fn replace(table: &mut BTreeMap<String, Vec<Ipv4Addr>>, owner: Ipv4Addr, names: Vec<String>) {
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
            private: HashMap::new(),
        }
    }

    /// Replace all names of one address, for everyone or for one viewer.
    pub(super) fn set(&mut self, address: Ipv4Addr, names: Vec<String>, viewer: Option<Ipv4Addr>) {
        match viewer {
            None => replace(&mut self.shared, address, names),
            Some(viewer) => replace(self.private.entry(viewer).or_default(), address, names),
        }
    }

    /// A member keeps only the names of this network.
    pub(super) fn blind(&mut self, viewer: Ipv4Addr) {
        self.private.remove(&viewer);
    }

    /// Several containers can share a name.
    pub(super) fn find(&self, name: &str, client: Ipv4Addr) -> Option<&[Ipv4Addr]> {
        let private = || self.private.get(&client)?.get(name);
        self.shared.get(name).or_else(private).map(Vec::as_slice)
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
}
