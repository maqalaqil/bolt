//! `bolt diag report` collects facts for a bug report. It copies a fixed list
//! of facts, never whole files, environment values, names or logs. Paths that
//! identify the user are replaced everywhere before anything is written.
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    env,
    ffi::OsString,
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

const USAGE: &str = "usage: bolt diag report [-o FILE | -o -]";

/// Kernel settings that decide whether containers can start.
const SETTINGS: [&str; 7] = [
    "kernel/apparmor_restrict_unprivileged_userns",
    "kernel/unprivileged_userns_clone",
    "kernel/pid_max",
    "net/core/fb_tunnels_only_for_init_net",
    "net/ipv4/ip_unprivileged_port_start",
    "user/max_net_namespaces",
    "user/max_user_namespaces",
];

pub fn execute(store: &Path, args: Vec<OsString>) -> Result<i32> {
    let mut args = args.into_iter();
    ensure!(args.next().is_some_and(|arg| arg == "report"), USAGE);
    let output = match args.next() {
        None => None,
        Some(flag) if flag == "-o" || flag == "--output" => Some(args.next().context(USAGE)?),
        Some(_) => bail!(USAGE),
    };
    ensure!(args.next().is_none(), USAGE);
    let text = redact(
        &serde_json::to_string_pretty(&report(store))?,
        &private(store),
    );
    if output.as_ref().is_some_and(|path| path == "-") {
        println!("{text}");
        return Ok(0);
    }
    let (mut file, path) = match output {
        Some(path) => create(PathBuf::from(path))?,
        None => unused()?,
    };
    writeln!(file, "{text}").with_context(|| format!("writing {}", path.display()))?;
    println!("{}", path.display());
    eprintln!("Read the file before you share it. It has no names, logs or environment values.");
    Ok(0)
}

fn create(path: PathBuf) -> Result<(File, PathBuf)> {
    let file = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .with_context(|| format!("creating {}", path.display()))?;
    Ok((file, path))
}

fn unused() -> Result<(File, PathBuf)> {
    for n in 1..1000 {
        match create(PathBuf::from(format!("bolt-report-{n}.json"))) {
            Err(e)
                if e.downcast_ref::<io::Error>().map(io::Error::kind)
                    == Some(io::ErrorKind::AlreadyExists) => {}
            result => return result,
        }
    }
    bail!("too many reports here, choose a name with -o FILE")
}

fn report(store: &Path) -> Value {
    let settings: serde_json::Map<_, _> = SETTINGS
        .iter()
        .map(|name| (name.replace('/', "."), json!(super::setting(name))))
        .collect();
    json!({
        "report": 1,
        "doctor": super::summary(&super::checks(store)),
        "system": {
            "kernel": super::release(),
            "architecture": env::consts::ARCH,
            "distribution": distribution(),
            "wsl": Path::new("/proc/sys/fs/binfmt_misc/WSLInterop").exists(),
            "cpus": std::thread::available_parallelism().map_or(0, usize::from),
            "memory_mib": memory_mib(),
            "settings": settings,
        },
        // Counts only. Names often contain projects and customers.
        "store": {
            "images": entries(&store.join("tags")),
            "volumes": entries(&store.join("volumes")),
            "services": entries(&store.join("services")),
        },
        "variables_set": variables(env::vars_os().map(|(name, _)| name)),
    })
}

/// Which of Bolt's own settings are in use, by name. Values never leave.
fn variables(names: impl Iterator<Item = OsString>) -> Vec<String> {
    const KNOWN: [&str; 2] = ["BOLT_HOME", "BOLT_CGROUP_PARENT"];
    let mut set: Vec<_> = names
        .filter_map(|name| name.into_string().ok())
        .filter(|name| KNOWN.contains(&name.as_str()))
        .collect();
    set.sort();
    set
}

fn distribution() -> Option<String> {
    let text = fs::read_to_string("/etc/os-release").ok()?;
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
            .map(|value| value.trim_matches('"').to_owned())
    };
    Some(format!(
        "{} {}",
        field("ID")?,
        field("VERSION_ID").unwrap_or_default()
    ))
}

fn memory_mib() -> Option<u64> {
    let text = fs::read_to_string("/proc/meminfo").ok()?;
    let kib = text
        .lines()
        .find_map(|line| line.strip_prefix("MemTotal:"))?;
    Some(kib.split_whitespace().next()?.parse::<u64>().ok()? >> 10)
}

fn entries(dir: &Path) -> usize {
    fs::read_dir(dir).map_or(0, |entries| entries.flatten().count())
}

/// Text that identifies the user, with the longest first so that a store
/// inside the home directory is not replaced in part.
fn private(store: &Path) -> Vec<(String, &'static str)> {
    let path = |value: OsString| value.into_string().ok().filter(|s| s.len() > 1);
    let mut found: Vec<_> = [
        (path(store.as_os_str().to_owned()), "<store>"),
        (
            env::var_os("BOLT_CGROUP_PARENT").and_then(path),
            "<cgroup parent>",
        ),
        (env::var_os("HOME").and_then(path), "<home>"),
        (env::var_os("TMPDIR").and_then(path), "<tmp>"),
        (
            fs::read_to_string("/proc/sys/kernel/hostname")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| s.len() > 3 && s != "localhost"),
            "<host>",
        ),
    ]
    .into_iter()
    .filter_map(|(text, label)| Some((text?, label)))
    .collect();
    found.sort_by_key(|(text, _)| std::cmp::Reverse(text.len()));
    found
}

fn redact(text: &str, private: &[(String, &str)]) -> String {
    private.iter().fold(text.to_owned(), |text, (from, to)| {
        // Match the text as JSON shows it, with its quotes escaped.
        let quoted = Value::from(from.as_str()).to_string();
        text.replace(&quoted[1..quoted.len() - 1], to)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variables_are_listed_by_name_and_only_when_known() {
        let names = ["BOLT_HOME", "BOLT_TOKEN", "AWS_SECRET_ACCESS_KEY"];
        assert_eq!(
            variables(names.into_iter().map(OsString::from)),
            ["BOLT_HOME"]
        );
    }

    #[test]
    fn private_paths_are_replaced_longest_first() {
        let private = [
            ("/home/ana/\"x\"".to_owned(), "<store>"),
            ("/home/ana".to_owned(), "<home>"),
        ];
        let text = json!(["/home/ana/\"x\"/run", "/home/ana/y"]).to_string();
        assert_eq!(redact(&text, &private), r#"["<store>/run","<home>/y"]"#);
    }
}
