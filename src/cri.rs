//! `bolt node`: Bolt as a Kubernetes container runtime (CRI v1) for a kubelet
//! on this machine. The kubelet connects to a Unix socket and speaks gRPC.
//!
//! Images come from Bolt's store. Pods and containers are containers of
//! Bolt's API server (`bolt serve`), which must run for the same store.
mod containers;
mod engine;
mod fields;
mod images;
mod logs;
mod pods;
mod proto;
mod server;

use anyhow::{bail, Context, Result};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

const USAGE: &str = "usage: bolt node serve [--socket PATH] [--engine PATH]";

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
            let (mut socket, mut engine) = (None, None);
            for pair in rest.chunks(2) {
                let [flag, path] = pair else { bail!(USAGE) };
                let slot = match flag.as_str() {
                    "--socket" => &mut socket,
                    "--engine" => &mut engine,
                    _ => bail!(USAGE),
                };
                if path.is_empty() || slot.replace(PathBuf::from(path)).is_some() {
                    bail!(USAGE);
                }
            }
            let socket = socket.unwrap_or_else(|| default_socket(store));
            let engine = engine.unwrap_or_else(|| store.join("run/bolt.sock"));
            server::serve(store, &socket, &engine).context("serving the container runtime")?;
            Ok(0)
        }
        Some((help, [])) if help == "--help" || help == "-h" => {
            println!("{USAGE}");
            Ok(0)
        }
        _ => bail!(USAGE),
    }
}
