//! The text of a container's own /etc/hosts.
use super::{Kind, Mode};
use std::{
    fmt::Write as _,
    fs,
    net::{IpAddr, Ipv4Addr},
};

const COMMON: &str = "127.0.0.1\tlocalhost
::1\tlocalhost ip6-localhost ip6-loopback
fe00::\tip6-localnet
ff00::\tip6-mcastprefix
ff02::1\tip6-allnodes
ff02::2\tip6-allrouters
";

/// One `--add-host` entry. Without an address it names the host.
pub(crate) type Entry = (String, Option<IpAddr>);

impl Mode {
    /// Nothing for an offline container without entries of its own. It sees
    /// the file of its image.
    pub(crate) fn hosts_file(&self, hostname: &str) -> Option<String> {
        if self.kind() == Kind::Shared {
            return self.shared_hosts();
        }
        let own = self.host_address();
        if own.is_none() && self.dns.hosts.is_empty() {
            return None;
        }
        let mut text = COMMON.to_owned();
        if self.on_host() {
            // Called before the container leaves the host's root.
            text = fs::read_to_string("/etc/hosts").unwrap_or(text);
            if !text.ends_with('\n') {
                text.push('\n');
            }
        } else if let Some(own) = own {
            let full = match self.dns.domain.as_str() {
                "" => String::new(),
                domain => format!("{hostname}.{domain} "),
            };
            writeln!(text, "{own}\t{full}{hostname}").unwrap();
            if let Some(own) = self.main_wide() {
                writeln!(text, "{own}\t{full}{hostname}").unwrap();
            }
        }
        let host = self.main_gateway().unwrap_or(Ipv4Addr::LOCALHOST);
        for (name, address) in &self.dns.hosts {
            writeln!(text, "{}\t{name}", address.unwrap_or(host.into())).unwrap();
        }
        Some(text)
    }

    /// Called in the container's own UTS namespace.
    pub(crate) fn set_domain(&self) -> std::io::Result<()> {
        let domain = &self.dns.domain;
        // SAFETY: the kernel copies the name, which is passed by length.
        if !domain.is_empty()
            && unsafe { libc::setdomainname(domain.as_ptr().cast(), domain.len()) } < 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// The address under which a connected container knows itself.
    fn host_address(&self) -> Option<Ipv4Addr> {
        match self.kind() {
            // Both use a file of somebody else.
            Kind::None | Kind::Shared => None,
            Kind::Loopback | Kind::ApiLoopback | Kind::Host => Some(Ipv4Addr::LOCALHOST),
            Kind::Bridge | Kind::Outbound => self.main_address().or(self.address),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_follow_the_name_of_the_container() {
        let mut mode = Mode::default();
        assert_eq!(mode.hosts_file("web"), None);
        mode.dns.hosts = vec![
            ("db".into(), Some(Ipv4Addr::new(10, 1, 0, 9).into())),
            ("v6".into(), Some("2001:db8::1".parse().unwrap())),
        ];
        let entries = "10.1.0.9\tdb\n2001:db8::1\tv6\n";
        assert_eq!(mode.hosts_file("web"), Some(format!("{COMMON}{entries}")));
        mode.set("loopback").unwrap();
        mode.dns.domain = "example.test".into();
        let own = "127.0.0.1\tweb.example.test web\n";
        let expected = format!("{COMMON}{own}{entries}");
        assert_eq!(mode.hosts_file("web"), Some(expected));
    }
}
