//! The Compose file schema as data. Normalizing a document validates it and
//! replaces every short notation with one long form, so merging files and
//! planning a project deal with a single shape.
use super::{forms, units};
use anyhow::{bail, ensure, Context, Result};
use std::{
    cell::RefCell,
    collections::BTreeSet,
    path::{Component, PathBuf},
    rc::Rc,
};
use yaml_serde::{Mapping, Number, Value};

pub(super) enum Kind {
    Any,
    /// A string. The schema rejects numbers here.
    Text,
    /// Text or a number, stored as text.
    Scalar,
    /// Permissions as a number or octal text, stored as octal text with a
    /// leading zero. YAML reads 0o750 as a number and keeps 0750 as text.
    Mode,
    Bool,
    /// A switch that is off by default. Explicit false is the same as absent.
    Flag,
    Int,
    Float,
    Bytes,
    /// Bytes, or -1 for no limit.
    Swap,
    Duration,
    Choice(&'static [&'static str]),
    /// Compare with the schema's pattern for pull policies.
    PullPolicy,
    /// A host path relative to the file that contains it.
    Path,
    /// A path, remote build context or other URL.
    Source,
    Command,
    /// NAME=VALUE entries or a map. Unset names stay null.
    Variables,
    /// NAME=VALUE entries or a map. Null becomes empty text.
    Labels,
    Hosts,
    /// One item or a list of items.
    OneOrMore(&'static Kind),
    /// A list of unique items.
    List(&'static Kind),
    /// A list that also accepts short text for an item.
    Short(forms::Short, &'static Kind),
    Map(&'static Kind),
    /// A map, or a list of its keys. Each listed key gets a default value.
    Keyed(forms::Entry, &'static Kind),
    /// Text that stands for an object.
    Or(forms::Entry, &'static Kind),
    Nullable(&'static Kind),
    Object(&'static [(&'static str, Kind)], &'static [&'static str]),
}
use Kind::*;

type Fields = &'static [(&'static str, Kind)];

const TEXTS: Kind = List(&Text);
const OPTIONS: Kind = Labels;

const ULIMITS: Kind = Map(&Or(
    forms::limit,
    &Object(&[("soft", Int), ("hard", Int)], &["soft", "hard"]),
));

const FILE_REFERENCE: Kind = Short(
    forms::file_reference,
    &Object(
        &[
            ("source", Text),
            ("target", Text),
            ("uid", Text),
            ("gid", Text),
            ("mode", Scalar),
        ],
        &[],
    ),
);

const DEVICE_REQUEST: Kind = List(&Object(
    &[
        ("capabilities", TEXTS),
        ("count", Or(forms::device_count, &Int)),
        ("device_ids", TEXTS),
        ("driver", Text),
        ("options", Labels),
    ],
    &[],
));

const BUILD: Kind = Or(
    forms::build,
    &Object(
        &[
            ("context", Source),
            ("dockerfile", Text),
            ("dockerfile_inline", Text),
            ("entitlements", TEXTS),
            ("args", Variables),
            ("ssh", Or(forms::ssh, &TEXTS)),
            ("labels", Labels),
            ("cache_from", TEXTS),
            ("cache_to", TEXTS),
            ("no_cache", Flag),
            ("no_cache_filter", OneOrMore(&Text)),
            ("additional_contexts", Labels),
            ("network", Text),
            ("provenance", Any),
            ("sbom", Any),
            ("pull", Flag),
            ("target", Text),
            ("shm_size", Bytes),
            ("extra_hosts", Hosts),
            ("isolation", Text),
            ("privileged", Flag),
            ("secrets", FILE_REFERENCE),
            ("tags", TEXTS),
            ("ulimits", ULIMITS),
            ("platforms", TEXTS),
        ],
        &[],
    ),
);

const HOOK: Kind = List(&Object(
    &[
        ("command", Command),
        ("user", Text),
        ("privileged", Flag),
        ("working_dir", Text),
        ("environment", Variables),
    ],
    &["command"],
));

const DEVELOP: Kind = Object(
    &[(
        "watch",
        List(&Object(
            &[
                ("path", Path),
                (
                    "action",
                    Choice(&["rebuild", "sync", "restart", "sync+restart", "sync+exec"]),
                ),
                ("target", Text),
                ("ignore", OneOrMore(&Text)),
                ("include", OneOrMore(&Text)),
                (
                    "exec",
                    Object(
                        &[
                            ("command", Command),
                            ("user", Text),
                            ("privileged", Flag),
                            ("working_dir", Text),
                            ("environment", Variables),
                        ],
                        &["command"],
                    ),
                ),
                ("initial_sync", Flag),
            ],
            &["path", "action"],
        )),
    )],
    &[],
);

const UPDATE: Kind = Object(
    &[
        ("parallelism", Int),
        ("delay", Duration),
        ("failure_action", Text),
        ("monitor", Duration),
        ("max_failure_ratio", Float),
        ("order", Choice(&["start-first", "stop-first"])),
    ],
    &[],
);

const DEPLOY: Kind = Object(
    &[
        ("mode", Text),
        ("endpoint_mode", Text),
        ("replicas", Int),
        ("labels", Labels),
        ("rollback_config", UPDATE),
        ("update_config", UPDATE),
        (
            "resources",
            Object(
                &[
                    (
                        "limits",
                        Object(&[("cpus", Float), ("memory", Bytes), ("pids", Int)], &[]),
                    ),
                    (
                        "reservations",
                        Object(
                            &[
                                ("cpus", Float),
                                ("memory", Bytes),
                                ("generic_resources", List(&Any)),
                                ("devices", DEVICE_REQUEST),
                            ],
                            &[],
                        ),
                    ),
                ],
                &[],
            ),
        ),
        (
            "restart_policy",
            Object(
                &[
                    ("condition", Text),
                    ("delay", Duration),
                    ("max_attempts", Int),
                    ("window", Duration),
                ],
                &[],
            ),
        ),
        (
            "placement",
            Object(
                &[
                    ("constraints", TEXTS),
                    ("preferences", List(&Object(&[("spread", Text)], &[]))),
                    ("max_replicas_per_node", Int),
                ],
                &[],
            ),
        ),
    ],
    &[],
);

const BLKIO_LIMIT: Kind = List(&Object(&[("path", Text), ("rate", Bytes)], &[]));

const MOUNT: Kind = Short(
    forms::mount,
    &Object(
        &[
            (
                "type",
                Choice(&["bind", "volume", "tmpfs", "cluster", "npipe", "image"]),
            ),
            ("source", Text),
            ("target", Text),
            ("read_only", Flag),
            ("consistency", Text),
            (
                "bind",
                Object(
                    &[
                        ("propagation", Text),
                        ("create_host_path", Bool),
                        (
                            "recursive",
                            Choice(&["enabled", "disabled", "writable", "readonly"]),
                        ),
                        ("selinux", Choice(&["z", "Z"])),
                    ],
                    &[],
                ),
            ),
            (
                "volume",
                Object(
                    &[("labels", Labels), ("nocopy", Flag), ("subpath", Text)],
                    &[],
                ),
            ),
            ("tmpfs", Object(&[("size", Bytes), ("mode", Mode)], &[])),
            ("image", Object(&[("subpath", Text)], &[])),
        ],
        &["type"],
    ),
);

const PORT: Kind = Short(
    forms::port,
    &Object(
        &[
            ("name", Text),
            ("mode", Text),
            ("host_ip", Text),
            ("target", Int),
            ("published", Scalar),
            ("protocol", Text),
            ("app_protocol", Text),
        ],
        &["target"],
    ),
);

const SERVICE_FIELDS: Fields = &[
    ("annotations", Labels),
    ("attach", Bool),
    (
        "blkio_config",
        Object(
            &[
                ("device_read_bps", BLKIO_LIMIT),
                ("device_read_iops", BLKIO_LIMIT),
                ("device_write_bps", BLKIO_LIMIT),
                ("device_write_iops", BLKIO_LIMIT),
                ("weight", Int),
                (
                    "weight_device",
                    List(&Object(&[("path", Text), ("weight", Int)], &[])),
                ),
            ],
            &[],
        ),
    ),
    ("build", BUILD),
    ("cap_add", TEXTS),
    ("cap_drop", TEXTS),
    ("cgroup", Choice(&["host", "private"])),
    ("cgroup_parent", Text),
    ("command", Command),
    ("configs", FILE_REFERENCE),
    ("container_name", Text),
    ("cpu_count", Int),
    ("cpu_percent", Float),
    ("cpu_period", Int),
    ("cpu_quota", Int),
    ("cpu_rt_period", Scalar),
    ("cpu_rt_runtime", Scalar),
    ("cpu_shares", Int),
    ("cpus", Float),
    ("cpuset", Text),
    (
        "credential_spec",
        Object(&[("config", Text), ("file", Path), ("registry", Text)], &[]),
    ),
    (
        "depends_on",
        Keyed(
            forms::dependency,
            &Object(
                &[
                    (
                        "condition",
                        Choice(&[
                            "service_started",
                            "service_healthy",
                            "service_completed_successfully",
                        ]),
                    ),
                    ("restart", Flag),
                    ("required", Bool),
                ],
                &["condition"],
            ),
        ),
    ),
    ("deploy", DEPLOY),
    ("develop", DEVELOP),
    ("device_cgroup_rules", TEXTS),
    (
        "devices",
        Short(
            forms::device,
            &Object(
                &[("source", Text), ("target", Text), ("permissions", Text)],
                &["source"],
            ),
        ),
    ),
    ("dns", OneOrMore(&Text)),
    ("dns_opt", TEXTS),
    ("dns_search", OneOrMore(&Text)),
    ("domainname", Text),
    ("entrypoint", Command),
    (
        "env_file",
        OneOrMore(&Or(
            forms::env_file,
            &Object(
                &[("path", Path), ("required", Bool), ("format", Text)],
                &["path"],
            ),
        )),
    ),
    ("environment", Variables),
    ("expose", List(&Scalar)),
    (
        "extends",
        Or(
            forms::extends,
            &Object(&[("service", Text), ("file", Path)], &["service"]),
        ),
    ),
    ("external_links", TEXTS),
    ("extra_hosts", Hosts),
    ("gpus", Or(forms::all_gpus, &DEVICE_REQUEST)),
    ("group_add", List(&Scalar)),
    (
        "healthcheck",
        Object(
            &[
                ("test", Or(forms::health_test, &Any)),
                ("interval", Duration),
                ("timeout", Duration),
                ("retries", Int),
                ("start_period", Duration),
                ("start_interval", Duration),
                ("disable", Flag),
            ],
            &[],
        ),
    ),
    ("hostname", Text),
    ("image", Text),
    ("init", Bool),
    ("ipc", Text),
    ("isolation", Text),
    ("label_file", OneOrMore(&Path)),
    ("labels", Labels),
    ("links", TEXTS),
    (
        "logging",
        Object(&[("driver", Text), ("options", OPTIONS)], &[]),
    ),
    ("mac_address", Text),
    ("mem_limit", Bytes),
    ("mem_reservation", Bytes),
    ("mem_swappiness", Int),
    ("memswap_limit", Swap),
    (
        "models",
        Keyed(
            forms::nothing,
            &Nullable(&Object(&[("endpoint_var", Text), ("model_var", Text)], &[])),
        ),
    ),
    ("network_mode", Text),
    (
        "networks",
        Keyed(
            forms::nothing,
            &Nullable(&Object(
                &[
                    ("aliases", TEXTS),
                    ("interface_name", Text),
                    ("ipv4_address", Text),
                    ("ipv6_address", Text),
                    ("link_local_ips", TEXTS),
                    ("mac_address", Text),
                    ("driver_opts", OPTIONS),
                    ("priority", Int),
                    ("gw_priority", Int),
                ],
                &[],
            )),
        ),
    ),
    ("oom_kill_disable", Flag),
    ("oom_score_adj", Int),
    ("pid", Text),
    ("pids_limit", Int),
    ("platform", Text),
    ("ports", PORT),
    ("post_start", HOOK),
    ("pre_stop", HOOK),
    ("privileged", Flag),
    ("profiles", TEXTS),
    (
        "provider",
        Object(&[("type", Text), ("options", Any)], &["type"]),
    ),
    ("pull_policy", PullPolicy),
    ("pull_refresh_after", Text),
    ("read_only", Flag),
    ("restart", Text),
    ("runtime", Text),
    ("scale", Int),
    ("secrets", FILE_REFERENCE),
    ("security_opt", TEXTS),
    ("shm_size", Bytes),
    ("stdin_open", Flag),
    ("stop_grace_period", Duration),
    ("stop_signal", Text),
    ("storage_opt", OPTIONS),
    ("sysctls", Labels),
    ("tmpfs", OneOrMore(&Text)),
    ("tty", Flag),
    ("ulimits", ULIMITS),
    ("use_api_socket", Flag),
    ("user", Text),
    ("userns_mode", Text),
    ("uts", Text),
    ("volumes", MOUNT),
    ("volumes_from", TEXTS),
    ("working_dir", Text),
];

pub(super) const SERVICE: Kind = Object(SERVICE_FIELDS, &[]);

const EXTERNAL: Kind = Or(forms::external, &Object(&[("name", Text)], &[]));

const STORED_FILE: Kind = Object(
    &[
        ("name", Text),
        ("content", Text),
        ("environment", Text),
        ("file", Path),
        ("external", EXTERNAL),
        ("labels", Labels),
        ("driver", Text),
        ("driver_opts", OPTIONS),
        ("template_driver", Text),
    ],
    &[],
);

pub(super) const PROJECT: Kind = Object(
    &[
        ("version", Text),
        ("name", Text),
        (
            "include",
            List(&Or(
                forms::include,
                &Object(
                    &[
                        ("path", OneOrMore(&Path)),
                        ("project_directory", Path),
                        ("env_file", OneOrMore(&Path)),
                    ],
                    &["path"],
                ),
            )),
        ),
        ("services", Map(&SERVICE)),
        (
            "networks",
            Map(&Nullable(&Object(
                &[
                    ("name", Text),
                    ("driver", Text),
                    ("driver_opts", OPTIONS),
                    (
                        "ipam",
                        Object(
                            &[
                                ("driver", Text),
                                (
                                    "config",
                                    List(&Object(
                                        &[
                                            ("subnet", Text),
                                            ("ip_range", Text),
                                            ("gateway", Text),
                                            ("aux_addresses", Labels),
                                        ],
                                        &[],
                                    )),
                                ),
                                ("options", OPTIONS),
                            ],
                            &[],
                        ),
                    ),
                    ("external", EXTERNAL),
                    // Bolt distinguishes a missing policy from false.
                    ("internal", Bool),
                    ("enable_ipv4", Bool),
                    ("enable_ipv6", Bool),
                    ("attachable", Flag),
                    ("labels", Labels),
                ],
                &[],
            ))),
        ),
        (
            "volumes",
            Map(&Nullable(&Object(
                &[
                    ("name", Text),
                    ("driver", Text),
                    ("driver_opts", OPTIONS),
                    ("external", EXTERNAL),
                    ("labels", Labels),
                ],
                &[],
            ))),
        ),
        ("secrets", Map(&STORED_FILE)),
        ("configs", Map(&STORED_FILE)),
        (
            "models",
            Map(&Object(
                &[
                    ("name", Text),
                    ("model", Text),
                    ("context_size", Int),
                    ("runtime_flags", TEXTS),
                ],
                &["model"],
            )),
        ),
    ],
    &[],
);

/// Where a document lives, and the warnings found while reading it.
#[derive(Clone)]
pub(super) struct Scope {
    pub dir: PathBuf,
    pub home: Option<PathBuf>,
    pub warnings: Rc<RefCell<BTreeSet<String>>>,
    /// Files may still be merged on top, so keep values equal to a default.
    pub partial: bool,
}

impl Scope {
    pub fn within(&self, dir: &std::path::Path) -> Self {
        Self {
            dir: dir.to_owned(),
            ..self.clone()
        }
    }

    pub fn warn(&self, text: String) {
        self.warnings.borrow_mut().insert(text);
    }

    /// Resolve against the document directory without touching the disk.
    pub fn path(&self, text: &str) -> Result<String> {
        ensure!(!text.contains('\0'), "NUL in a path");
        let path = match (text.strip_prefix('~'), &self.home) {
            (Some(""), Some(home)) => home.clone(),
            (Some(rest), Some(home)) if rest.starts_with('/') => home.join(&rest[1..]),
            _ if text.starts_with('/') => return Ok(text.to_owned()),
            _ => self.dir.join(text),
        };
        let mut clean = PathBuf::new();
        for part in path.components() {
            match part {
                Component::ParentDir => {
                    clean.pop();
                }
                Component::CurDir => (),
                part => clean.push(part),
            }
        }
        Ok(clean.to_str().context("a path is not UTF-8")?.to_owned())
    }
}

pub(super) fn is_extension(key: &str) -> bool {
    key.starts_with("x-")
}

pub(super) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// Text for a scalar, spelled as Docker Compose prints it.
pub(super) fn scalar(value: &Value) -> Option<String> {
    Some(match value {
        Value::String(text) => text.clone(),
        Value::Bool(value) => value.to_string(),
        Value::Number(n) if n.is_f64() => units::float(n.as_f64()?),
        Value::Number(n) => n.to_string(),
        _ => return None,
    })
}

fn describe(value: &Value) -> &'static str {
    match value {
        Value::Null => "nothing",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "text",
        Value::Sequence(_) => "a list",
        Value::Mapping(_) => "a mapping",
        Value::Tagged(_) => "a tagged value",
    }
}

fn expect(wanted: &str, value: &Value) -> anyhow::Error {
    anyhow::anyhow!("expected {wanted}, found {}", describe(value))
}

/// Validate `value` and return its long form, or None if it changes nothing.
pub(super) fn normalize(
    kind: &Kind,
    value: Value,
    at: &str,
    scope: &Scope,
) -> Result<Option<Value>> {
    let child = |name: &str| match at {
        "" => name.to_owned(),
        _ => format!("{at}.{name}"),
    };
    let here = || match at {
        "" => "the Compose file".to_owned(),
        _ => at.to_owned(),
    };
    match kind {
        Any => return Ok(Some(value)),
        Nullable(_) if value.is_null() => return Ok(Some(value)),
        Nullable(inner) => return normalize(inner, value, at, scope),
        _ if value.is_null() => {
            // An empty block such as `environment:` sets nothing.
            let resource = matches!(kind, Object(..)) && at.matches('.').count() <= 1;
            if resource && scope.partial {
                return Ok(Some(value));
            }
            ensure!(!resource, "{}: expected a mapping, found nothing", here());
            return Ok(None);
        }
        Map(inner) => {
            let Value::Mapping(entries) = value else {
                return Err(expect("a mapping", &value).context(here()));
            };
            let mut out = Mapping::new();
            for (key, item) in entries {
                let name = key.as_str().unwrap_or_default();
                ensure!(valid_name(name), "{}: invalid name {name:?}", here());
                if let Some(item) = normalize(inner, item, &child(name), scope)? {
                    out.insert(key, item);
                }
            }
            return Ok(Some(Value::Mapping(out)));
        }
        Object(fields, required) => {
            let Value::Mapping(entries) = value else {
                return Err(expect("a mapping", &value).context(here()));
            };
            let mut out = Mapping::new();
            for (key, item) in entries {
                let name = key.as_str().unwrap_or_default();
                if is_extension(name) {
                    out.insert(key, item);
                    continue;
                }
                let (_, kind) = fields
                    .iter()
                    .find(|(field, _)| *field == name)
                    .with_context(|| format!("{}: unknown field {name:?}", here()))?;
                let empty_list = matches!(kind, Command) && item.is_null();
                if let Some(item) = normalize(kind, item, &child(name), scope)? {
                    out.insert(key, item);
                } else if empty_list {
                    // Null restores the image default when files are merged.
                    out.insert(key, Value::Null);
                }
            }
            for name in *required {
                ensure!(out.contains_key(*name), "{}: {name} is required", here());
            }
            return Ok(Some(Value::Mapping(out)));
        }
        OneOrMore(inner) => {
            let items = match value {
                Value::Sequence(items) => items,
                item => vec![item],
            };
            return list(inner, items, at, scope).map(Some);
        }
        List(inner) => {
            let Value::Sequence(items) = value else {
                return Err(expect("a list", &value).context(here()));
            };
            return list(inner, items, at, scope).map(Some);
        }
        Short(expand, inner) => {
            let Value::Sequence(items) = value else {
                return Err(expect("a list", &value).context(here()));
            };
            let mut long = Vec::new();
            for (i, item) in items.into_iter().enumerate() {
                match scalar(&item) {
                    Some(text) => long.extend(
                        expand(&text, scope)
                            .with_context(|| format!("{at}[{i}]"))?
                            .into_iter()
                            .map(Value::Mapping),
                    ),
                    None => long.push(item),
                }
            }
            return list(inner, long, at, scope).map(Some);
        }
        Keyed(entry, inner) => {
            let mut out = Mapping::new();
            match value {
                Value::Mapping(entries) => {
                    for (key, item) in entries {
                        let name = key.as_str().unwrap_or_default();
                        ensure!(valid_name(name), "{}: invalid name {name:?}", here());
                        let item = normalize(inner, item, &child(name), scope)?
                            .with_context(|| format!("{}: expected a mapping", child(name)))?;
                        out.insert(key, item);
                    }
                }
                Value::Sequence(items) => {
                    for item in items {
                        let name = item
                            .as_str()
                            .filter(|name| valid_name(name))
                            .with_context(|| format!("{}: expected a list of names", here()))?;
                        let record = entry(&item, scope)?.context("missing entry")?;
                        ensure!(
                            out.insert(name.into(), record).is_none(),
                            "{}: {name} is listed twice",
                            here()
                        );
                    }
                }
                other => return Err(expect("a mapping or a list", &other).context(here())),
            }
            return Ok(Some(Value::Mapping(out)));
        }
        Or(short, inner) => {
            return match short(&value, scope).with_context(here)? {
                Some(long) => normalize_long(inner, long, at, scope),
                None => normalize(inner, value, at, scope),
            };
        }
        _ => (),
    }
    leaf(kind, value, scope).with_context(here)
}

/// A short form can already be in its final shape, such as a plain limit.
fn normalize_long(kind: &Kind, value: Value, at: &str, scope: &Scope) -> Result<Option<Value>> {
    match (&value, kind) {
        (Value::Mapping(_), Object(..)) | (Value::Sequence(_), List(_)) => {
            normalize(kind, value, at, scope)
        }
        _ => Ok(Some(value)),
    }
}

fn list(kind: &Kind, items: Vec<Value>, at: &str, scope: &Scope) -> Result<Value> {
    let mut out: Vec<Value> = Vec::with_capacity(items.len());
    for (i, item) in items.into_iter().enumerate() {
        let item = normalize(kind, item, &format!("{at}[{i}]"), scope)?
            .with_context(|| format!("{at}[{i}]: expected a value"))?;
        if !out.contains(&item) {
            out.push(item);
        }
    }
    Ok(Value::Sequence(out))
}

fn leaf(kind: &Kind, value: Value, scope: &Scope) -> Result<Option<Value>> {
    let text = value.as_str();
    let number = |n: Option<f64>| n.filter(|n| n.is_finite());
    Ok(Some(match kind {
        Text => {
            let text = text.ok_or_else(|| expect("text. Quote the value", &value))?;
            ensure!(!text.contains('\0'), "NUL in a value");
            value
        }
        Scalar => match &value {
            Value::Bool(_) => return Err(expect("text or a number", &value)),
            _ => scalar(&value)
                .ok_or_else(|| expect("text or a number", &value))?
                .into(),
        },
        Mode => {
            let bits = match text {
                Some(text) => {
                    let digits = text.trim_start_matches("0o");
                    u32::from_str_radix(digits, 8).ok()
                }
                None => value.as_u64().and_then(|n| n.try_into().ok()),
            };
            let bits = bits
                .filter(|bits| *bits <= 0o7777)
                .ok_or_else(|| expect("permissions such as 0750", &value))?;
            format!("0{bits:o}").into()
        }
        Bool | Flag => {
            let state = match (&value, text) {
                (Value::Bool(state), _) => *state,
                (_, Some(text)) => {
                    units::boolean(text).with_context(|| format!("invalid boolean {text:?}"))?
                }
                _ => return Err(expect("true or false", &value)),
            };
            if !state && matches!(kind, Flag) && !scope.partial {
                return Ok(None);
            }
            state.into()
        }
        Int => {
            let n = match text {
                Some(text) => text.trim().parse::<i64>().ok(),
                None => value
                    .as_i64()
                    .or_else(|| value.as_f64().filter(|n| n.fract() == 0.).map(|n| n as i64)),
            };
            n.ok_or_else(|| expect("a whole number", &value))?.into()
        }
        Float => {
            let n = number(text.map_or_else(|| value.as_f64(), |t| t.trim().parse().ok()))
                .ok_or_else(|| expect("a number", &value))?;
            if n == 0. && !scope.partial {
                return Ok(None);
            }
            if n.fract() == 0. && n.abs() < 1e15 {
                Value::Number(Number::from(n as i64))
            } else {
                n.into()
            }
        }
        Bytes | Swap => {
            let text = scalar(&value).ok_or_else(|| expect("a size such as 64m", &value))?;
            if matches!(kind, Swap) && text == "-1" {
                return Ok(Some(text.into()));
            }
            units::bytes(&text)?.to_string().into()
        }
        Duration => {
            let text = text.ok_or_else(|| expect("a duration such as 30s", &value))?;
            units::show_duration(units::duration(text)?).into()
        }
        Choice(options) => {
            let text = text.ok_or_else(|| expect("text", &value))?;
            ensure!(
                options.contains(&text),
                "expected one of {}",
                options.join(", ")
            );
            value
        }
        PullPolicy => {
            let text = text.ok_or_else(|| expect("text", &value))?;
            ensure!(
                matches!(
                    text,
                    "always"
                        | "never"
                        | "build"
                        | "if_not_present"
                        | "missing"
                        | "refresh"
                        | "daily"
                        | "weekly"
                ) || text
                    .strip_prefix("every_")
                    .is_some_and(|every| units::duration(every).is_ok()),
                "unknown pull policy {text:?}"
            );
            value
        }
        Path => {
            let text = text.ok_or_else(|| expect("a path", &value))?;
            ensure!(!text.is_empty(), "expected a path");
            scope.path(text)?.into()
        }
        Source => {
            let text = text.ok_or_else(|| expect("a build context", &value))?;
            forms::source(text, scope)?.into()
        }
        Command => forms::command(&value, scope)?,
        Variables => Value::Mapping(forms::pairs(&value, true)?),
        Labels => Value::Mapping(forms::pairs(&value, false)?),
        Hosts => forms::hosts(&value)?,
        _ => bail!("unexpected schema entry"),
    }))
}
