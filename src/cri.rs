//! `bolt node`: Bolt as a Kubernetes container runtime (CRI v1) for a kubelet
//! on this machine. The kubelet connects to a Unix socket and speaks gRPC.
//!
//! This first part answers the runtime's version and status and serves the
//! image service from Bolt's store. Pods and containers follow.
mod images;
mod proto;
mod server;

use anyhow::{bail, Context, Result};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

const USAGE: &str = "usage: bolt node serve [--socket PATH]";

/// The socket that kubelet's `--container-runtime-endpoint` names.
fn default_socket(store: &Path) -> PathBuf {
    store.join("run/cri.sock")
}

pub(crate) fn execute(store: &Path, args: Vec<OsString>) -> Result<i32> {
    let args = args
        .into_iter()
        .map(OsString::into_string)
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| anyhow::anyhow!("arguments must be UTF-8"))?;
    match args.split_first() {
        Some((command, rest)) if command == "serve" => {
            let socket = match rest {
                [] => default_socket(store),
                [flag, path] if flag == "--socket" && !path.is_empty() => PathBuf::from(path),
                _ => bail!(USAGE),
            };
            server::serve(store, &socket).context("serving the container runtime")?;
            Ok(0)
        }
        Some((help, [])) if help == "--help" || help == "-h" => {
            println!("{USAGE}");
            Ok(0)
        }
        _ => bail!(USAGE),
    }
}
