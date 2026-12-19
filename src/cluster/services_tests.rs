use super::*;

#[derive(Default)]
struct Fake {
    open: Vec<(Ipv4Addr, Port)>,
    /// Ports of other programs.
    taken: HashSet<u16>,
}

impl Ports for Fake {
    fn open(&mut self, service: Ipv4Addr, port: Port) -> Result<(), String> {
        if self.taken.contains(&port.number) {
            return Err("in use".into());
        }
        assert!(self.open.iter().all(|(_, open)| *open != port), "{port:?}");
        self.open.push((service, port));
        Ok(())
    }

    fn close(&mut self, service: Ipv4Addr) {
        self.open.retain(|(open, _)| *open != service);
    }
}

fn service(name: &str, address: &str, ports: &[u16]) -> Value {
    let ports: Vec<_> = ports
        .iter()
        .map(|port| json!({"port": port, "targetPort": 80, "protocol": "TCP"}))
        .collect();
    json!({
        "metadata": {"namespace": "default", "name": name},
        "spec": {"type": "LoadBalancer", "clusterIP": address, "ports": ports},
        "status": {"loadBalancer": {}}
    })
}

fn event(kind: &str, service: &Value) -> Value {
    json!({"type": kind, "object": service})
}

fn numbers(services: &Services<Fake>) -> Vec<u16> {
    let open = services.ports.open.iter();
    open.map(|(_, port)| port.number).collect()
}

#[test]
fn a_service_gets_its_ports_until_it_goes() {
    let mut services = Services::new(Fake::default());
    let mut web = service("web", "10.43.0.9", &[8080, 8443]);
    let (key, status) = services.event(&event("ADDED", &web)).unwrap();
    assert_eq!(key, "default/web");
    let ingress = &status["loadBalancer"]["ingress"];
    assert_eq!(ingress[0]["hostname"], "localhost");
    assert_eq!(ingress[0]["ports"][1]["port"], 8443);
    assert_eq!(numbers(&services), [8080, 8443]);
    // Our own change comes back and must not cause another.
    web["status"] = status;
    assert_eq!(services.event(&event("MODIFIED", &web)), None);
    web["spec"]["ports"] = json!([{"port": 9000}]);
    assert!(services.event(&event("MODIFIED", &web)).is_some());
    assert_eq!(numbers(&services), [9000]);
    assert_eq!(services.event(&event("DELETED", &web)), None);
    assert!(services.ports.open.is_empty());
}

#[test]
fn only_load_balancers_without_another_owner_count() {
    let mut services = Services::new(Fake::default());
    let mut web = service("web", "10.43.0.9", &[8080]);
    web["spec"]["type"] = "ClusterIP".into();
    assert_eq!(services.event(&event("ADDED", &web)), None);
    web["spec"]["type"] = "LoadBalancer".into();
    web["spec"]["loadBalancerClass"] = "other.test/lb".into();
    assert_eq!(services.event(&event("MODIFIED", &web)), None);
    assert!(services.ports.open.is_empty());
    web["spec"]["loadBalancerClass"] = Value::Null;
    assert!(services.event(&event("MODIFIED", &web)).is_some());
    web["metadata"]["deletionTimestamp"] = "2026-01-01T00:00:00Z".into();
    assert_eq!(services.event(&event("MODIFIED", &web)), None);
    assert!(services.ports.open.is_empty());
}

#[test]
fn a_port_that_is_taken_opens_once_it_is_free() {
    let mut services = Services::new(Fake::default());
    services.ports.taken = HashSet::from([80]);
    let both = service("both", "10.43.0.8", &[80, 8080]);
    let (_, status) = services.event(&event("ADDED", &both)).unwrap();
    let ports = &status["loadBalancer"]["ingress"][0]["ports"];
    assert_eq!(ports[0]["error"], "PortUnavailable");
    assert!(ports[1]["error"].is_null());
    // A service without any open port stays pending.
    let low = service("low", "10.43.0.9", &[80]);
    assert_eq!(services.event(&event("ADDED", &low)), None);
    let problems: Vec<_> = services.problems().collect();
    assert_eq!(
        problems,
        [
            ("default/both", 80, "in use"),
            ("default/low", 80, "in use")
        ]
    );
    assert!(services.retry().is_empty());
    services.ports.taken.clear();
    let low = event("DELETED", &low);
    services.event(&low);
    let updates = services.retry();
    assert_eq!(updates.len(), 1);
    assert!(updates[0].1["loadBalancer"]["ingress"][0]["ports"][0]["error"].is_null());
    assert_eq!(numbers(&services), [8080, 80]);
    assert_eq!(services.problems().count(), 0);
}

#[test]
fn a_list_replaces_what_nobody_saw() {
    let mut services = Services::new(Fake::default());
    let (one, two) = (
        service("one", "10.43.0.1", &[8001]),
        service("two", "10.43.0.2", &[8002]),
    );
    assert_eq!(services.list(&json!({"items": [one, two]})).len(), 2);
    // `one` went and `three` took its port.
    let three = service("three", "10.43.0.3", &[8001]);
    assert_eq!(services.list(&json!({"items": [three]})).len(), 1);
    assert_eq!(numbers(&services), [8001]);
    let datagrams = json!({"items": [{
        "metadata": {"namespace": "kube", "name": "dns"},
        "spec": {"type": "LoadBalancer", "clusterIP": "10.43.0.4", "ports": [
            {"port": 8053, "protocol": "UDP"}, {"port": 8053, "protocol": "TCP"},
            {"port": 8054, "protocol": "SCTP"}
        ]}
    }]});
    let updates = services.list(&datagrams);
    let ports = &updates[0].1["loadBalancer"]["ingress"][0]["ports"];
    assert_eq!(ports.as_array().unwrap().len(), 2);
    assert_eq!(numbers(&services), [8053, 8053]);
}
