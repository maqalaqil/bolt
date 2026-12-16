//! Read the options of `docker network create`. Each one is either followed
//! or refused by name.
use super::{filters::UniqueMap, labels, networks};
use crate::network::{Addresses, Plan, Range};
use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr},
};

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase", deny_unknown_fields)]
pub(super) struct Create {
    pub(super) name: String,
    pub(super) internal: bool,
    driver: String,
    scope: String,
    pub(super) labels: Option<UniqueMap<String>>,
    ingress: bool,
    attachable: bool,
    config_only: bool,
    config_from: Value,
    options: Option<UniqueMap<String>>,
    #[serde(rename = "IPAM")]
    ipam: Option<Ipam>,
    #[serde(rename = "EnableIPv6")]
    ipv6: Option<bool>,
    #[serde(rename = "EnableIPv4")]
    ipv4: Option<bool>,
    #[serde(rename = "CheckDuplicate")]
    _duplicate: Option<bool>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase", deny_unknown_fields)]
struct Ipam {
    driver: String,
    config: Option<Vec<Pool>>,
    options: Value,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Pool {
    #[serde(rename = "Subnet")]
    subnet: String,
    #[serde(rename = "IPRange")]
    range: String,
    #[serde(rename = "Gateway")]
    gateway: String,
    #[serde(rename = "AuxiliaryAddresses", alias = "AuxAddress")]
    auxiliary: Option<BTreeMap<String, Ipv4Addr>>,
    /// Docker reports usage here. Clients can send an inspection back.
    #[serde(rename = "Status")]
    _status: Value,
}

/// What a new network looks like, apart from its addresses.
#[derive(Clone, Debug, Default)]
pub(super) struct Options {
    /// As given by the client, for inspection.
    pub(super) given: BTreeMap<String, String>,
    isolated: bool,
    silent: bool,
    mtu: Option<u32>,
    bridge: Option<String>,
    device: Option<String>,
    publish: Option<IpAddr>,
}

fn flag(value: &str) -> Result<bool> {
    // Go's strconv.ParseBool.
    match value {
        "1" | "t" | "T" | "true" | "TRUE" | "True" => Ok(true),
        "0" | "f" | "F" | "false" | "FALSE" | "False" => Ok(false),
        _ => bail!("expected true or false, got {value:?}"),
    }
}

/// Linux device names have at most 15 bytes.
fn device(value: &str, longest: usize) -> Result<String> {
    let valid = |b: u8| b.is_ascii_alphanumeric() || b"-_.".contains(&b);
    ensure!(
        (1..=longest).contains(&value.len())
            && value.bytes().all(valid)
            && !value.starts_with(['.', '-'])
            && value != "lo",
        "invalid device name {value:?}"
    );
    Ok(value.to_owned())
}

impl Options {
    fn parse(given: BTreeMap<String, String>, internal: bool) -> Result<Self> {
        let mut options = Self::default();
        for (key, value) in &given {
            let part = key.strip_prefix("com.docker.network.").unwrap_or_default();
            options
                .set(part, value, internal)
                .with_context(|| format!("network option {key}"))?;
        }
        options.given = given;
        Ok(options)
    }

    fn set(&mut self, key: &str, value: &str, internal: bool) -> Result<()> {
        match key {
            "bridge.name" => self.bridge = Some(device(value, 15)?),
            "bridge.enable_icc" => self.isolated = !flag(value)?,
            "bridge.enable_ip_masquerade" => ensure!(
                flag(value)?,
                "containers always use the host's address outside, because routing their own needs root"
            ),
            "bridge.host_binding_ipv4" => {
                let ip: Ipv4Addr = value.parse().context("expected an IPv4 address")?;
                self.publish = Some(ip.into());
            }
            "bridge.inhibit_ipv4" => self.silent = flag(value)?,
            "bridge.gateway_mode_ipv4" => match value {
                "" | "nat" => (),
                "isolated" => ensure!(internal, "isolated needs an internal network"),
                "routed" | "nat-unprotected" => {
                    bail!("{value} needs routes on the host, which need root")
                }
                _ => bail!("unknown gateway mode {value:?}"),
            },
            "driver.mtu" => {
                let mtu: u32 = value.parse().context("expected a number")?;
                ensure!((68..=65535).contains(&mtu), "expected 68 to 65535");
                self.mtu = Some(mtu);
            }
            // Leave room for a number.
            "container_iface_prefix" => self.device = Some(device(value, 12)?),
            _ => bail!("this option is not supported"),
        }
        Ok(())
    }

    /// The bridge of an inhibited network has no address, so nothing leaves.
    fn outbound(&self, internal: bool) -> bool {
        !internal && !self.silent
    }

    pub(super) fn plan(&self, addresses: Addresses, internal: bool) -> Plan {
        let mut plan = Plan::new(addresses, self.outbound(internal));
        plan.isolated = self.isolated;
        plan.mtu = self.mtu;
        plan.publish = self.publish;
        if let Some(bridge) = &self.bridge {
            plan.bridge.clone_from(bridge);
        }
        if let Some(device) = &self.device {
            plan.device.clone_from(device);
        }
        plan
    }
}

impl Pool {
    fn addresses(self) -> Result<Option<Addresses>> {
        let auxiliary = self.auxiliary.unwrap_or_default();
        if self.subnet.is_empty() {
            ensure!(
                self.range.is_empty() && self.gateway.is_empty() && auxiliary.is_empty(),
                "an IP range, gateway or auxiliary address needs a subnet"
            );
            return Ok(None);
        }
        ensure!(
            !self.subnet.contains(':'),
            "IPv6 subnets are not supported yet"
        );
        let range = Range::parse(&self.subnet)?;
        let pool = (!self.range.is_empty()).then(|| Range::parse(&self.range));
        let gateway = (!self.gateway.is_empty()).then(|| self.gateway.parse());
        let gateway = gateway.transpose().context("invalid gateway address")?;
        Addresses::chosen(range, pool.transpose()?, gateway, auxiliary).map(Some)
    }
}

impl Create {
    pub(super) fn parse(body: &[u8]) -> Result<Self> {
        ensure!(
            body.trim_ascii_start().starts_with(b"{"),
            "expected network options object"
        );
        let request: Self = serde_json::from_slice(body)?;
        networks::validate_project(&request.name)?;
        ensure!(
            matches!(request.driver.as_str(), "" | "bridge")
                && matches!(request.scope.as_str(), "" | "local")
                && !request.ingress
                && !request.attachable
                && !request.config_only
                && networks::empty(&request.config_from),
            "only local networks with the bridge driver are supported"
        );
        ensure!(
            request.ipv6 != Some(true) && request.ipv4 != Some(false),
            "only IPv4 networks are supported"
        );
        Ok(request)
    }

    pub(super) fn options(&mut self) -> Result<Options> {
        let given = self.options.take().map(|map| map.0).unwrap_or_default();
        Options::parse(given.into_iter().collect(), self.internal)
    }

    pub(super) fn addresses(&mut self) -> Result<Option<Addresses>> {
        let ipam = self.ipam.take().unwrap_or_default();
        ensure!(
            matches!(ipam.driver.as_str(), "" | "default") && networks::empty(&ipam.options),
            "only the default IPAM driver without options is supported"
        );
        let mut pools = ipam.config.unwrap_or_default();
        ensure!(pools.len() <= 1, "at most one IPv4 subnet per network");
        pools.pop().map_or(Ok(None), Pool::addresses)
    }

    pub(super) fn labels(&mut self) -> Result<labels::Labels> {
        labels::Labels::from_map(self.labels.take())
    }
}

/// The IPAM section of an inspected network.
pub(super) fn inspect(addresses: &Addresses, gateway: bool) -> Value {
    let mut config = json!({"Subnet": addresses.subnet.to_string()});
    if let Some(range) = addresses.pool {
        config["IPRange"] = json!(range.to_string());
    }
    if gateway || addresses.chosen {
        config["Gateway"] = json!(addresses.subnet.gateway);
    }
    if !addresses.reserved.is_empty() {
        config["AuxiliaryAddresses"] = json!(addresses.reserved);
    }
    json!([config])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create(extra: Value) -> Result<(Option<Addresses>, Options)> {
        let mut body = json!({"Name":"team"});
        for (key, value) in extra.as_object().unwrap() {
            body[key] = value.clone();
        }
        let mut create = Create::parse(body.to_string().as_bytes())?;
        Ok((create.addresses()?, create.options()?))
    }

    #[test]
    fn subnets_and_reserved_addresses_are_read() {
        let (none, _) = create(json!({"IPAM":{"Driver":"default","Config":[{}]}})).unwrap();
        assert!(none.is_none());
        let config = json!({
            "Subnet":"172.28.0.0/16","IPRange":"172.28.5.0/24","Gateway":"172.28.0.9",
            "AuxiliaryAddresses":{"nas":"172.28.5.1"}
        });
        let (found, _) = create(json!({"IPAM":{"Config":[config]}})).unwrap();
        let found = found.unwrap();
        assert_eq!(found.free(|_| false), Some([172, 28, 5, 0].into()));
        assert_eq!(inspect(&found, true), json!([config]));
        for bad in [
            json!({"IPAM":{"Config":[{"Gateway":"172.28.0.9"}]}}),
            json!({"IPAM":{"Config":[{"Subnet":"fd00::/64"}]}}),
            json!({"IPAM":{"Config":[{"Subnet":"10.1.0.0/16"},{"Subnet":"10.2.0.0/16"}]}}),
            json!({"IPAM":{"Config":[{"Subnet":"10.1.0.0/16","Gateway":"10.2.0.1"}]}}),
            json!({"IPAM":{"Driver":"dhcp"}}),
            json!({"IPAM":{"Options":{"a":"b"}}}),
            json!({"Driver":"overlay"}),
            json!({"EnableIPv6":true}),
        ] {
            assert!(create(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn bridge_options_are_followed_or_refused() {
        let options = |internal: bool, pairs: &[(&str, &str)]| {
            let map: BTreeMap<_, _> = pairs
                .iter()
                .map(|(k, v)| (format!("com.docker.network.{k}"), v))
                .collect();
            create(json!({"Internal":internal,"Options":map})).map(|(_, options)| options)
        };
        let subnet = Range::parse("10.1.0.0/16").unwrap();
        let addresses = Addresses::chosen(subnet, None, None, BTreeMap::new()).unwrap();
        let plain = options(false, &[]).unwrap().plan(addresses.clone(), false);
        assert!(plain.outbound && !plain.isolated && plain.mtu.is_none());
        let chosen = options(
            false,
            &[
                ("bridge.name", "team0"),
                ("bridge.enable_icc", "false"),
                ("bridge.enable_ip_masquerade", "true"),
                ("bridge.host_binding_ipv4", "127.0.0.1"),
                ("bridge.gateway_mode_ipv4", "nat"),
                ("driver.mtu", "1400"),
                ("container_iface_prefix", "net"),
            ],
        )
        .unwrap();
        assert_eq!(chosen.publish, Some([127, 0, 0, 1].into()));
        assert_eq!(chosen.given.len(), 7);
        let plan = chosen.plan(addresses.clone(), false);
        assert_eq!((plan.isolated, plan.mtu), (true, Some(1400)));
        assert_eq!((&*plan.bridge, &*plan.device), ("team0", "net"));
        let silent = options(false, &[("bridge.inhibit_ipv4", "1")]).unwrap();
        assert!(!silent.plan(addresses, false).outbound);
        assert!(options(true, &[("bridge.gateway_mode_ipv4", "isolated")]).is_ok());
        for (key, value) in [
            ("bridge.gateway_mode_ipv4", "isolated"),
            ("bridge.gateway_mode_ipv4", "routed"),
            ("bridge.enable_ip_masquerade", "false"),
            ("bridge.enable_icc", "maybe"),
            ("bridge.name", "a name"),
            ("bridge.name", "sixteen-letters-"),
            ("driver.mtu", "1"),
            ("bridge.host_binding_ipv4", "::1"),
            ("bridge.unknown", "1"),
        ] {
            assert!(options(false, &[(key, value)]).is_err(), "{key}={value}");
        }
    }
}
