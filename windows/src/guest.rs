//! The record that Bolt Desktop keeps about its own WSL guest.
use std::{io, path::Path};

const HOME: &str = "/home/bolt";
const ENGINE: &str = "/home/bolt/.bolt-desktop/bolt";
/// WSL shows this folder in every distribution of the Windows user.
const SHARED: &str = "/mnt/wsl/bolt/docker.sock";
const SOCKET: &str = "/home/bolt/.bolt-desktop/docker.sock";

/// Give the engine account a range of user IDs for containers and a control
/// group of its own. Without either, containers still run, but only as root or
/// without limits. Nothing here depends on user input except the path in $1.
const PREPARE: &str = r#"cd /
users() {
    helper=$(wslpath "$1") || return
    for file in /etc/subuid /etc/subgid; do
        grep -qs '^bolt:' $file || echo bolt:100000:65536 >>$file
    done
    cmp -s "$helper" /usr/bin/newuidmap && cmp -s "$helper" /usr/bin/newgidmap && return
    for name in newuidmap newgidmap; do
        cp "$helper" /usr/bin/.$name && chown 0:0 /usr/bin/.$name && chmod 4755 /usr/bin/.$name &&
            mv -f /usr/bin/.$name /usr/bin/$name || return
    done
}
limits() {
    top=/sys/fs/cgroup
    [ -f $top/cgroup.controllers ] || { echo 'this WSL version has no unified control groups'; return 1; }
    mkdir -p $top/bolt/engine || return
    for group in $top $top/bolt; do
        for controller in cpu cpuset io memory pids; do
            echo +$controller >$group/cgroup.subtree_control
        done
    done
    for group in $top/bolt $top/bolt/engine; do
        chown bolt:bolt $group $group/cgroup.procs $group/cgroup.threads $group/cgroup.subtree_control || return
    done
    echo $$ >$top/bolt/engine/cgroup.procs
}
mkdir -p /mnt/wsl/bolt && chmod 700 /mnt/wsl/bolt && chown bolt:bolt /mnt/wsl/bolt
users "$1" >&2 || echo 'bolt-engine: containers can only use the root user' >&2
if limits >&2; then
    export BOLT_CGROUP_PARENT=/sys/fs/cgroup/bolt
else
    echo 'bolt-engine: containers run without resource limits' >&2
fi
"#;

pub struct Guest {
    name: String,
    token: String,
}

fn hex(text: &str, length: usize) -> bool {
    text.len() == length
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Guest {
    /// Anything unexpected is refused, because the name goes to wsl.exe.
    pub fn parse(record: &str) -> Option<Self> {
        let record: serde_json::Value = serde_json::from_str(record).ok()?;
        let name = record["name"].as_str()?;
        let token = record["token"].as_str()?;
        let valid = hex(name.strip_prefix("Bolt-")?, 24)
            && hex(token, 64)
            && record["ready"].as_bool() == Some(true);
        valid.then(|| Self {
            name: name.to_owned(),
            token: token.to_owned(),
        })
    }

    pub fn load(folder: &Path) -> io::Result<Self> {
        let missing = "Bolt's Linux guest is not set up yet. Open Bolt once, then try again.";
        let record = std::fs::read_to_string(folder.join("runtime.json"))
            .map_err(|_| io::Error::other(missing))?;
        Self::parse(&record).ok_or_else(|| io::Error::other(missing))
    }

    fn run(&self, user: &str, folder: &str, command: &[&str]) -> Vec<String> {
        let prefix = [
            "--distribution",
            &self.name,
            "--user",
            user,
            "--cd",
            folder,
            "--exec",
        ];
        prefix
            .iter()
            .chain(command)
            .map(ToString::to_string)
            .collect()
    }

    pub fn identity(&self) -> Vec<String> {
        self.run("bolt", HOME, &["/bin/cat", "/etc/bolt-runtime-id"])
    }

    pub fn is(&self, identity: &[u8]) -> bool {
        identity.trim_ascii() == self.token.as_bytes()
    }

    /// Prepare the guest as its administrator, then run the relay as the
    /// regular user. `helper` is the Windows path of `bolt-idmap`.
    pub fn relay(&self, helper: &str) -> Vec<String> {
        let script = format!(
            "{PREPARE}exec su -s /bin/sh bolt -c 'exec {ENGINE} relay {SHARED} {SOCKET}'\n"
        );
        let command = ["/bin/sh", "-c", &script, "bolt-start", helper];
        self.run("root", "/", &command)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_a_complete_record() {
        let record = |name: &str, token: &str, ready| {
            format!(r#"{{"name":"{name}","token":"{token}","ready":{ready}}}"#)
        };
        let (name, token) = (format!("Bolt-{}", "a1".repeat(12)), "0f".repeat(32));
        let guest = Guest::parse(&record(&name, &token, true)).unwrap();
        assert!(guest.is(format!("{token}\n").as_bytes()) && !guest.is(b""));
        let relay = guest.relay(r"C:\Program Files\Bolt\bolt-idmap");
        assert_eq!((&*relay[1], &*relay[3]), (&*name, "root"));
        assert!(relay[9].ends_with("docker.sock'\n") && relay[11].ends_with("bolt-idmap"));
        assert!(Guest::parse(&record(&name, &token, false)).is_none());
        assert!(Guest::parse(&record("Ubuntu", &token, true)).is_none());
        assert!(Guest::parse(&record("Bolt-a --shutdown", &token, true)).is_none());
        assert!(Guest::parse(&record(&name, "short", true)).is_none());
        assert!(Guest::parse("{").is_none());
    }
}
