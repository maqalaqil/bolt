//! Finds the web port behind a local name. The server is asked, so names
//! follow containers without any registration.
use super::{routes::Routes, Backends, Missing};
use crate::client::Client;
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::{
    net::{Ipv4Addr, SocketAddrV4, TcpStream},
    path::PathBuf,
    sync::Arc,
    thread,
    time::Duration,
};

const NAME_LABEL: &str = "bolt.domain";
const PORT_LABEL: &str = "bolt.domain.port";
const PROJECT_LABEL: &str = "com.docker.compose.project";
const SERVICE_LABEL: &str = "com.docker.compose.service";
const TIMEOUT: Duration = Duration::from_secs(5);

pub(super) struct Published {
    socket: PathBuf,
    routes: Arc<Routes>,
}

impl Published {
    pub(super) fn new(socket: PathBuf) -> Result<Self> {
        let routes = Arc::new(Routes::default());
        let (follower, server) = (routes.clone(), socket.clone());
        thread::Builder::new()
            .name("events".into())
            .stack_size(128 * 1024)
            .spawn(move || follower.follow(&server))?;
        Ok(Self { socket, routes })
    }

    fn dial(port: u16) -> Result<TcpStream> {
        let address = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
        TcpStream::connect(address).with_context(|| format!("connecting to {address}"))
    }
}

impl Backends for Published {
    fn open(&self, name: &str) -> Result<TcpStream> {
        // A container that just stopped refuses. Then the server knows more.
        if let Some(socket) = self.routes.get(name).and_then(|p| Self::dial(p).ok()) {
            return Ok(socket);
        }
        let mark = self.routes.mark();
        let list = Client::new(&self.socket, Some(TIMEOUT))
            .json("GET", "/v1.44/containers/json", None)
            .context("asking the Bolt server for its containers")?;
        let port = host_port(&list, name)?;
        self.routes.keep(name, port, mark);
        Self::dial(port)
    }
}

/// A container can ask for names of its own, separated by commas.
fn claims(container: &Value, name: &str) -> bool {
    container["Labels"][NAME_LABEL].as_str().is_some_and(|all| {
        all.split(',')
            .any(|own| own.trim().eq_ignore_ascii_case(name))
    })
}

/// A container matches by its name, or as SERVICE.PROJECT for Compose.
fn matches(container: &Value, name: &str) -> bool {
    let named = container["Names"].as_array().is_some_and(|names| {
        names
            .iter()
            .filter_map(Value::as_str)
            .any(|n| n.trim_start_matches('/').eq_ignore_ascii_case(name))
    });
    let labels = &container["Labels"];
    named
        || match (
            labels[SERVICE_LABEL].as_str(),
            labels[PROJECT_LABEL].as_str(),
        ) {
            (Some(service), Some(project)) => {
                format!("{service}.{project}").eq_ignore_ascii_case(name)
            }
            _ => false,
        }
}

fn host_port(list: &Value, name: &str) -> Result<u16> {
    let list = list.as_array().context("unexpected container list")?;
    let mut claiming = list.iter().filter(|c| claims(c, name));
    let claimed = claiming.next();
    ensure!(
        claiming.next().is_none(),
        "several containers have the label {NAME_LABEL}={name}"
    );
    let container = claimed
        .or_else(|| list.iter().find(|c| matches(c, name)))
        .ok_or_else(|| Missing(name.to_owned()))?;
    let number = |port: &Value, key: &str| port[key].as_u64().and_then(|n| u16::try_from(n).ok());
    let mut ports: Vec<(u16, u16)> = container["Ports"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|port| port["Type"] == "tcp")
        .filter_map(|port| Some((number(port, "PrivatePort")?, number(port, "PublicPort")?)))
        .collect();
    ports.sort_unstable();
    ports.dedup_by_key(|(private, _)| *private);
    let find = |wanted: u16| ports.iter().find(|(private, _)| *private == wanted);
    if let Some(label) = container["Labels"][PORT_LABEL].as_str() {
        let wanted: u16 = label
            .parse()
            .with_context(|| format!("label {PORT_LABEL}={label} is not a port"))?;
        return find(wanted)
            .map(|(_, public)| *public)
            .with_context(|| format!("port {wanted} is not published"));
    }
    match (ports.as_slice(), find(80)) {
        ([], _) => bail!("the container publishes no TCP port"),
        ([(_, public)], _) | (_, Some((_, public))) => Ok(*public),
        _ => bail!("the container publishes several ports. Choose one with the label {PORT_LABEL}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn list(labels: Value, ports: &[(u16, u16)]) -> Value {
        let ports: Vec<_> = ports
            .iter()
            .map(|(private, public)| {
                json!({"IP":"127.0.0.1","PrivatePort":private,"PublicPort":public,"Type":"tcp"})
            })
            .collect();
        json!([{"Names":["/other"],"Labels":{},"Ports":[]},
               {"Names":["/Shop-web-1"],"Labels":labels,"Ports":ports}])
    }

    #[test]
    fn names_and_compose_services_are_found() {
        let labels = json!({PROJECT_LABEL:"shop", SERVICE_LABEL:"web"});
        let list = list(labels, &[(3000, 28001)]);
        assert_eq!(host_port(&list, "shop-web-1").unwrap(), 28001);
        assert_eq!(host_port(&list, "web.shop").unwrap(), 28001);
        for name in ["web", "shop", "web.shop.x"] {
            assert!(host_port(&list, name).unwrap_err().is::<Missing>());
        }
        let error = host_port(&list, "other").unwrap_err();
        assert!(error.to_string().contains("no TCP port"));
    }

    #[test]
    fn a_label_gives_a_container_names_of_its_own() {
        let labels = json!({NAME_LABEL: "Shop, pay.shop,other"});
        let mut list = list(labels, &[(80, 28001)]);
        for name in ["shop", "pay.shop", "other", "shop-web-1"] {
            assert_eq!(host_port(&list, name).unwrap(), 28001, "{name}");
        }
        assert!(host_port(&list, "pay").unwrap_err().is::<Missing>());
        list[0]["Labels"] = json!({NAME_LABEL: "shop"});
        let error = host_port(&list, "shop").unwrap_err();
        assert!(error.to_string().contains("several containers"), "{error}");
    }

    #[test]
    fn the_web_port_is_never_guessed() {
        let port = |labels, ports: &[_]| host_port(&list(labels, ports), "shop-web-1");
        assert_eq!(
            port(json!({}), &[(80, 28001), (443, 28002)]).unwrap(),
            28001
        );
        let error = port(json!({}), &[(3000, 28001), (9000, 28002)]).unwrap_err();
        assert!(error.to_string().contains(PORT_LABEL));
        let label = |value| json!({PORT_LABEL: value});
        let both = [(80, 28001), (9000, 28002)];
        assert_eq!(port(label("9000"), &both).unwrap(), 28002);
        assert!(port(label("81"), &both).is_err());
        assert!(port(label("web"), &both).is_err());
    }
}
