//! A privileged k3s node still runs inside Bolt's user namespace. Match the
//! cgroup layout and kubelet feature used by the built-in cluster launcher.
use super::Job;
use anyhow::{ensure, Context, Result};
use std::{fs, path::Path};

impl Job {
    pub(super) fn k3s_node(&self) -> bool {
        self.privileges.privileged
            && self.user.is_root()
            && !self.network.on_host()
            && matches!(self.args.as_slice(), [bin, command, ..]
                if bin == "/bin/k3s" && (command == "server" || command == "agent"))
    }

    pub(crate) fn configure_node(&mut self) {
        if !self.k3s_node() {
            return;
        }
        // Do not replace an operator's feature gates, config file, or a
        // rootlesskit launch. Do not reinterpret arguments after "--".
        for arg in &self.args[2..] {
            let text = arg.to_string_lossy();
            if text.contains("feature-gates")
                || matches!(
                    text.split('=').next(),
                    Some("--" | "--rootless" | "--config" | "-c" | "--disable-agent")
                )
            {
                return;
            }
        }
        if self
            .env
            .iter()
            .any(|(k, _)| k == "K3S_KUBELET_ARG" || k == "K3S_CONFIG_FILE")
        {
            return;
        }
        self.args
            .push("--kubelet-arg=feature-gates=KubeletInUserNamespace=true".into());
    }
}

// Only called after mounting our own cgroup2 namespace. PID 1 must leave
// the root before it can delegate domain controllers to nested workloads.
// Move only this process. Never migrate a host process or change its limits.
pub(super) fn delegate(root: &Path) -> Result<()> {
    let controllers = fs::read_to_string(root.join("cgroup.controllers"))?;
    let enable = controllers
        .split_whitespace()
        .map(|name| format!("+{name}"))
        .collect::<Vec<_>>()
        .join(" ");
    ensure!(!enable.is_empty(), "no cgroup controllers delegated to k3s");
    let node = root.join("node");
    fs::create_dir(&node).context("creating the k3s node cgroup")?;
    fs::write(node.join("cgroup.procs"), "0").context("joining the k3s node cgroup")?;
    fs::write(root.join("cgroup.subtree_control"), enable).context("delegating controllers to k3s")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn defaults_only_apply_to_privileged_nodes_without_an_explicit_policy() {
        let mut job = Job {
            args: vec!["/bin/k3s".into(), "server".into()],
            ..Default::default()
        };
        job.configure_node();
        assert_eq!(job.args.len(), 2);
        job.privileges.privileged = true;
        job.args
            .push("--kubelet-arg=feature-gates=KubeletInUserNamespace=false".into());
        job.configure_node();
        assert_eq!(job.args.len(), 3);
        job.args.pop();
        job.args[1] = "kubectl".into();
        job.configure_node();
        assert_eq!(job.args.len(), 2);
        job.args[1] = "server".into();
        job.configure_node();
        job.configure_node();
        assert_eq!(job.args.len(), 3);
        assert_eq!(
            job.args[2],
            "--kubelet-arg=feature-gates=KubeletInUserNamespace=true"
        );
    }
}
