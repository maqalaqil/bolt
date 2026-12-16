//! The parts of config.json that apply to Linux. A setting that Bolt knows
//! but cannot apply is an error. As the specification asks, unknown
//! properties are ignored.
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Config {
    pub oci_version: String,
    pub root: Option<Root>,
    #[serde(default, deserialize_with = "nullable")]
    pub hostname: String,
    #[serde(default, deserialize_with = "nullable")]
    pub domainname: String,
    #[serde(default, deserialize_with = "nullable")]
    pub mounts: Vec<Mount>,
    pub process: Option<Process>,
    #[serde(default, deserialize_with = "nullable")]
    pub linux: Linux,
    #[serde(default, deserialize_with = "nullable")]
    pub hooks: BTreeMap<String, Value>,
    #[serde(default, deserialize_with = "nullable")]
    pub annotations: BTreeMap<String, String>,
}

#[derive(Deserialize)]
pub(super) struct Root {
    pub path: PathBuf,
    #[serde(default)]
    pub readonly: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Mount {
    pub destination: PathBuf,
    #[serde(default, rename = "type", deserialize_with = "nullable")]
    pub kind: String,
    #[serde(default, deserialize_with = "nullable")]
    pub source: String,
    #[serde(default, deserialize_with = "nullable")]
    pub options: Vec<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub uid_mappings: Vec<Value>,
    #[serde(default, deserialize_with = "nullable")]
    pub gid_mappings: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Process {
    #[serde(default)]
    pub terminal: bool,
    #[serde(default)]
    pub user: User,
    #[serde(default, deserialize_with = "nullable")]
    pub args: Vec<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub env: Vec<String>,
    pub cwd: PathBuf,
    pub capabilities: Option<Capabilities>,
    #[serde(default, deserialize_with = "nullable")]
    pub rlimits: Vec<Rlimit>,
    #[serde(default)]
    pub no_new_privileges: bool,
    #[serde(default, deserialize_with = "nullable")]
    pub apparmor_profile: String,
    pub oom_score_adj: Option<i32>,
    #[serde(default, deserialize_with = "nullable")]
    pub selinux_label: String,
    pub scheduler: Option<Value>,
    pub io_priority: Option<Value>,
    pub cpu_affinity: Option<Value>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct User {
    pub uid: u32,
    pub gid: u32,
    pub umask: Option<u32>,
    #[serde(default, deserialize_with = "nullable")]
    pub additional_gids: Vec<u32>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Capabilities {
    #[serde(deserialize_with = "nullable")]
    pub bounding: Vec<String>,
    #[serde(deserialize_with = "nullable")]
    pub effective: Vec<String>,
    #[serde(deserialize_with = "nullable")]
    pub permitted: Vec<String>,
    #[serde(deserialize_with = "nullable")]
    pub inheritable: Vec<String>,
    #[serde(deserialize_with = "nullable")]
    pub ambient: Vec<String>,
}

#[derive(Deserialize)]
pub(super) struct Rlimit {
    #[serde(rename = "type")]
    pub kind: String,
    pub soft: u64,
    pub hard: u64,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(super) struct Linux {
    #[serde(deserialize_with = "nullable")]
    pub namespaces: Vec<Namespace>,
    #[serde(deserialize_with = "nullable")]
    pub uid_mappings: Vec<Mapping>,
    #[serde(deserialize_with = "nullable")]
    pub gid_mappings: Vec<Mapping>,
    #[serde(deserialize_with = "nullable")]
    pub devices: Vec<Device>,
    #[serde(deserialize_with = "nullable")]
    pub cgroups_path: String,
    #[serde(deserialize_with = "nullable")]
    pub resources: BTreeMap<String, Value>,
    #[serde(deserialize_with = "nullable")]
    pub rootfs_propagation: String,
    pub seccomp: Option<Value>,
    #[serde(deserialize_with = "nullable")]
    pub sysctl: BTreeMap<String, String>,
    #[serde(deserialize_with = "nullable")]
    pub masked_paths: Vec<PathBuf>,
    #[serde(deserialize_with = "nullable")]
    pub readonly_paths: Vec<PathBuf>,
    #[serde(deserialize_with = "nullable")]
    pub mount_label: String,
    pub personality: Option<Personality>,
    pub intel_rdt: Option<Value>,
    pub memory_policy: Option<Value>,
    #[serde(deserialize_with = "nullable")]
    pub time_offsets: BTreeMap<String, Value>,
    #[serde(deserialize_with = "nullable")]
    pub net_devices: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
pub(super) struct Namespace {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, deserialize_with = "nullable")]
    pub path: PathBuf,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub(super) struct Mapping {
    #[serde(rename = "containerID")]
    pub container: u32,
    #[serde(rename = "hostID")]
    pub host: u32,
    pub size: u32,
}

#[derive(Deserialize)]
pub(super) struct Device {
    pub path: PathBuf,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub major: i64,
    #[serde(default)]
    pub minor: i64,
}

#[derive(Deserialize)]
pub(super) struct Personality {
    pub domain: String,
    #[serde(default, deserialize_with = "nullable")]
    pub flags: Vec<String>,
}

/// Go programs write null for an empty value.
fn nullable<'de, D: Deserializer<'de>, T: Default + Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    Ok(Option::deserialize(d)?.unwrap_or_default())
}

/// Namespace types, their clone flags and their names below /proc/PID/ns.
pub(super) const NAMESPACES: [(&str, i32, &str); 7] = [
    ("user", libc::CLONE_NEWUSER, "user"),
    ("pid", libc::CLONE_NEWPID, "pid"),
    ("network", libc::CLONE_NEWNET, "net"),
    ("mount", libc::CLONE_NEWNS, "mnt"),
    ("ipc", libc::CLONE_NEWIPC, "ipc"),
    ("uts", libc::CLONE_NEWUTS, "uts"),
    ("cgroup", libc::CLONE_NEWCGROUP, "cgroup"),
];

impl Config {
    pub fn parse(json: &[u8]) -> Result<Self> {
        let config: Self = serde_json::from_slice(json).context("reading config.json")?;
        let major = config.oci_version.split('.').next();
        ensure!(
            matches!(major, Some("0" | "1")) && config.oci_version.split('.').count() >= 3,
            "unsupported ociVersion {:?}",
            config.oci_version
        );
        Ok(config)
    }

    /// Refuse a container that would not match its configuration. Returns
    /// warnings about settings that have no effect.
    pub fn validate(&self) -> Result<Vec<String>> {
        self.root.as_ref().context("root is missing")?;
        self.linux.validate()?;
        ensure!(
            self.linux.creates("mount"),
            "a new mount namespace is required"
        );
        for (name, value) in [
            ("hostname", &self.hostname),
            ("domainname", &self.domainname),
        ] {
            ensure!(
                value.is_empty() || self.linux.namespace("uts").is_some(),
                "{name} needs a UTS namespace"
            );
        }
        let hooks = self.hooks.values();
        ensure!(
            hooks.into_iter().all(is_empty),
            "hooks are not supported yet"
        );
        for mount in &self.mounts {
            ensure!(
                mount.uid_mappings.is_empty() && mount.gid_mappings.is_empty(),
                "ID mappings of the mount {:?} are not supported",
                mount.destination
            );
        }
        if let Some(process) = &self.process {
            process.validate()?;
        }
        let mut warnings = Vec::new();
        // Rules for devices restrict what host root could open. In a user
        // namespace nobody can create a device, and the host's permissions
        // decide who can open one that the configuration adds.
        if self.linux.resources.get("devices").is_some_and(|rules| {
            let denied = |rule: &Value| rule["allow"] == false && rule["major"].is_null();
            !is_empty(rules)
                && !rules
                    .as_array()
                    .is_some_and(|rules| rules.iter().all(denied))
        }) {
            warnings.push("device rules have no effect in a user namespace".into());
        }
        if !self.linux.cgroups_path.is_empty() {
            warnings.push(
                "cgroupsPath has no effect, the container stays in the cgroup of its caller".into(),
            );
        }
        if let Some(sets) = self.process.as_ref().and_then(|p| p.capabilities.as_ref()) {
            let names = [
                &sets.bounding,
                &sets.effective,
                &sets.permitted,
                &sets.inheritable,
                &sets.ambient,
            ];
            let mut unknown: Vec<_> = names
                .into_iter()
                .flatten()
                .filter(|name| crate::runtime::capabilities::bit(name).is_none())
                .collect();
            unknown.sort_unstable();
            unknown.dedup();
            let warning = |name| format!("ignoring the unknown capability {name:?}");
            warnings.extend(unknown.into_iter().map(warning));
        }
        Ok(warnings)
    }
}

fn is_empty(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Array(items) => items.is_empty(),
        Value::Object(fields) => fields.values().all(is_empty),
        _ => false,
    }
}

impl Process {
    fn validate(&self) -> Result<()> {
        ensure!(!self.args.is_empty(), "process.args is empty");
        ensure!(
            !self.args[0].is_empty(),
            "process.args starts with an empty program"
        );
        ensure!(
            self.cwd.is_absolute(),
            "process.cwd must be an absolute path"
        );
        for text in self.args.iter().chain(&self.env) {
            ensure!(!text.contains('\0'), "a process string contains NUL");
        }
        for (name, set) in [
            ("terminal", self.terminal),
            ("selinuxLabel", !self.selinux_label.is_empty()),
            ("scheduler", self.scheduler.is_some()),
            ("ioPriority", self.io_priority.is_some()),
            ("cpuAffinity", self.cpu_affinity.is_some()),
        ] {
            ensure!(!set, "process.{name} is not supported");
        }
        for (index, limit) in self.rlimits.iter().enumerate() {
            let earlier = &self.rlimits[..index];
            ensure!(
                earlier.iter().all(|other| other.kind != limit.kind),
                "duplicate limit {}",
                limit.kind
            );
            rlimit(&limit.kind)?;
        }
        Ok(())
    }
}

/// The kernel's number for a name such as RLIMIT_NOFILE.
pub(super) fn rlimit(name: &str) -> Result<u32> {
    Ok(match name {
        "RLIMIT_AS" => libc::RLIMIT_AS,
        "RLIMIT_CORE" => libc::RLIMIT_CORE,
        "RLIMIT_CPU" => libc::RLIMIT_CPU,
        "RLIMIT_DATA" => libc::RLIMIT_DATA,
        "RLIMIT_FSIZE" => libc::RLIMIT_FSIZE,
        "RLIMIT_LOCKS" => libc::RLIMIT_LOCKS,
        "RLIMIT_MEMLOCK" => libc::RLIMIT_MEMLOCK,
        "RLIMIT_MSGQUEUE" => libc::RLIMIT_MSGQUEUE,
        "RLIMIT_NICE" => libc::RLIMIT_NICE,
        "RLIMIT_NOFILE" => libc::RLIMIT_NOFILE,
        "RLIMIT_NPROC" => libc::RLIMIT_NPROC,
        "RLIMIT_RSS" => libc::RLIMIT_RSS,
        "RLIMIT_RTPRIO" => libc::RLIMIT_RTPRIO,
        "RLIMIT_RTTIME" => libc::RLIMIT_RTTIME,
        "RLIMIT_SIGPENDING" => libc::RLIMIT_SIGPENDING,
        "RLIMIT_STACK" => libc::RLIMIT_STACK,
        _ => bail!("unknown limit {name:?}"),
    } as u32)
}

impl Linux {
    pub fn namespace(&self, kind: &str) -> Option<&Namespace> {
        self.namespaces.iter().find(|ns| ns.kind == kind)
    }

    /// True if the container gets a new namespace of this type.
    pub fn creates(&self, kind: &str) -> bool {
        self.namespace(kind)
            .is_some_and(|ns| ns.path.as_os_str().is_empty())
    }

    fn validate(&self) -> Result<()> {
        for (index, ns) in self.namespaces.iter().enumerate() {
            ensure!(
                NAMESPACES.iter().any(|(kind, ..)| *kind == ns.kind),
                "unsupported namespace type {:?}",
                ns.kind
            );
            ensure!(
                self.namespaces[..index].iter().all(|n| n.kind != ns.kind),
                "duplicate {} namespace",
                ns.kind
            );
            ensure!(
                ns.path.as_os_str().is_empty() || ns.path.is_absolute(),
                "the path of the {} namespace must be absolute",
                ns.kind
            );
        }
        let mapped = !self.uid_mappings.is_empty() && !self.gid_mappings.is_empty();
        let unmapped = self.uid_mappings.is_empty() && self.gid_mappings.is_empty();
        if self.creates("user") {
            ensure!(
                mapped,
                "a new user namespace needs uidMappings and gidMappings"
            );
        } else {
            ensure!(unmapped, "ID mappings need a new user namespace");
        }
        for (name, set) in [
            ("mountLabel", !self.mount_label.is_empty()),
            ("intelRdt", self.intel_rdt.is_some()),
            ("memoryPolicy", self.memory_policy.is_some()),
            ("timeOffsets", !self.time_offsets.is_empty()),
            ("netDevices", !self.net_devices.is_empty()),
        ] {
            ensure!(!set, "linux.{name} is not supported");
        }
        for (name, value) in &self.resources {
            ensure!(
                name == "devices" || is_empty(value),
                "linux.resources.{name} is not supported yet"
            );
        }
        if let Some(personality) = &self.personality {
            ensure!(
                personality.flags.is_empty(),
                "personality flags are not supported"
            );
            personality.number()?;
        }
        for path in self.masked_paths.iter().chain(&self.readonly_paths) {
            ensure!(path.is_absolute(), "the path {path:?} is not absolute");
        }
        for key in self.sysctl.keys() {
            self.sysctl_allowed(key)?;
        }
        Ok(())
    }

    /// Only settings that belong to a namespace of the container.
    fn sysctl_allowed(&self, key: &str) -> Result<()> {
        const IPC: &str = "kernel.msgmax kernel.msgmnb kernel.msgmni kernel.sem \
            kernel.shmall kernel.shmmax kernel.shmmni kernel.shm_rmid_forced";
        let name = key.replace('/', ".");
        ensure!(
            !name.split('.').any(str::is_empty),
            "invalid sysctl {key:?}"
        );
        let kind = if name.starts_with("net.") {
            "network"
        } else if name.starts_with("fs.mqueue.") || IPC.split(' ').any(|known| known == name) {
            "ipc"
        } else if name == "kernel.domainname" {
            "uts"
        } else {
            bail!("the sysctl {key:?} does not belong to a namespace")
        };
        ensure!(
            self.namespace(kind).is_some(),
            "the sysctl {key:?} needs a {kind} namespace"
        );
        Ok(())
    }
}

impl Personality {
    pub fn number(&self) -> Result<libc::c_ulong> {
        match self.domain.as_str() {
            "LINUX" => Ok(0),
            "LINUX32" => Ok(8),
            other => bail!("unknown personality {other:?}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn minimal() -> Value {
        json!({
            "ociVersion": "1.0.0",
            "root": {"path": "rootfs"},
            "process": {"cwd": "/", "args": ["sh"], "user": {"uid": 0, "gid": 0}},
            "linux": {"namespaces": [{"type": "mount"}, {"type": "uts"}, {"type": "ipc"}]}
        })
    }

    fn check(change: Value) -> Result<Vec<String>> {
        let mut config = minimal();
        merge(&mut config, change);
        Config::parse(config.to_string().as_bytes())?.validate()
    }

    fn merge(target: &mut Value, change: Value) {
        match (target, change) {
            (Value::Object(target), Value::Object(change)) => {
                for (key, value) in change {
                    merge(target.entry(key).or_insert(Value::Null), value);
                }
            }
            (target, change) => *target = change,
        }
    }

    #[test]
    fn settings_that_cannot_be_applied_are_errors() {
        assert!(check(json!({})).unwrap().is_empty());
        for change in [
            json!({"ociVersion": "2.0.0"}),
            json!({"ociVersion": "one"}),
            json!({"root": null}),
            json!({"linux": {"namespaces": []}}),
            json!({"linux": {"namespaces": [{"type": "mount"}, {"type": "mount"}]}}),
            json!({"linux": {"namespaces": [{"type": "mount"}, {"type": "time"}]}}),
            json!({"linux": {"namespaces": [{"type": "mount"}, {"type": "pid", "path": "x"}]}}),
            json!({"linux": {"namespaces": [{"type": "mount"}, {"type": "user"}]}}),
            json!({"linux": {"uidMappings": [{"containerID": 0, "hostID": 0, "size": 1}]}}),
            json!({"linux": {"resources": {"memory": {"limit": 1}}}}),
            json!({"linux": {"sysctl": {"net.ipv4.ip_forward": "1"}}}),
            json!({"linux": {"sysctl": {"kernel.panic": "1"}}}),
            json!({"linux": {"sysctl": {"fs.mqueue/../../kernel/panic": "1"}}}),
            json!({"linux": {"maskedPaths": ["proc"]}}),
            json!({"linux": {"personality": {"domain": "BSD"}}}),
            json!({"linux": {"intelRdt": {"closID": "a"}}}),
            json!({"process": {"cwd": "relative"}}),
            json!({"process": {"args": []}}),
            json!({"process": {"rlimits": [{"type": "RLIMIT_TEST", "soft": 1, "hard": 1}]}}),
            json!({"process": {"rlimits": [
                {"type": "RLIMIT_CORE", "soft": 1, "hard": 1},
                {"type": "RLIMIT_CORE", "soft": 1, "hard": 1}]}}),
            json!({"hooks": {"poststop": [{"path": "/bin/true"}]}}),
        ] {
            assert!(check(change.clone()).is_err(), "{change}");
        }
    }

    #[test]
    fn empty_and_unknown_values_are_accepted() {
        for change in [
            json!({"unknown": {"property": true}}),
            json!({"mounts": null, "hooks": null, "annotations": null}),
            json!({"hooks": {"prestart": [], "poststop": null}}),
            json!({"linux": {"resources": {"memory": {}, "cpu": null}}}),
            json!({"linux": {"resources": {"devices": [{"allow": false, "access": "rwm"}]}}}),
            json!({"linux": {"sysctl": {"kernel.msgmax": "65536", "fs.mqueue.msg_max": "9"}}}),
        ] {
            let warnings = check(change.clone()).unwrap();
            assert!(warnings.is_empty(), "{change} {warnings:?}");
        }
        let rules = json!({"linux": {"resources": {"devices": [{"allow": true}]}}});
        assert_eq!(check(rules).unwrap().len(), 1);
    }
}
