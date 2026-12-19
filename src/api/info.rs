//! Read-only Docker discovery. Return only system-wide measurements and
//! aggregate Bolt counts, never the hostname, store path or image settings.
use super::{error, images, Http, Reply, State};
use anyhow::{ensure, Result};
use serde_json::json;
use std::{ffi::CStr, mem::MaybeUninit, path::Path};

pub(super) fn kernel_release() -> Option<String> {
    let mut uts = MaybeUninit::<libc::utsname>::uninit();
    // SAFETY: uname initializes the supplied struct on success. Its release
    // field is a NUL-terminated string valid until the local struct is dropped.
    unsafe {
        if libc::uname(uts.as_mut_ptr()) != 0 {
            return None;
        }
        let uts = uts.assume_init();
        CStr::from_ptr(uts.release.as_ptr())
            .to_str()
            .ok()
            .map(str::to_owned)
    }
}

fn measurement(key: libc::c_int) -> Option<u64> {
    // SAFETY: sysconf takes an integer selector and has no pointer arguments.
    let value = unsafe { libc::sysconf(key) };
    (value > 0).then_some(value as u64)
}

impl State {
    pub(super) fn info(&self, base: &Path, query: &str) -> Result<Reply> {
        ensure!(query.is_empty(), "unsupported info query");
        let Ok(images) = images::count(base) else {
            return Ok(error(
                500,
                "could not count local images (limit 1024 tags and 8 MiB of references)",
            ));
        };
        let total = self.jobs.len();
        let count = |paused: bool| {
            self.jobs
                .values()
                .filter(|c| c.running() && c.paused == paused)
                .count()
        };
        let (running, paused) = (count(false), count(true));
        let mut info = json!({
            "ServerVersion": env!("CARGO_PKG_VERSION"),
            "OSType": std::env::consts::OS,
            "Architecture": std::env::consts::ARCH,
            "Containers": total,
            "ContainersRunning": running,
            "ContainersPaused": paused,
            "ContainersStopped": total - running - paused,
            "Images": images,
            "Driver": "overlay",
            "Swarm": {"LocalNodeState": "inactive"},
            // The Python SDK reads these without checking.
            "Debug": false,
            "ExperimentalBuild": false,
            "Warnings": ["Bolt supports a subset of the Docker Engine API. CPU and memory totals describe the Linux host. Individual job limits may differ."]
        });
        if let (Some(reason), Some(warnings)) = (
            crate::runtime::identity::limitation(),
            info["Warnings"].as_array_mut(),
        ) {
            warnings.push(json!(format!(
                "Only the root user can run in containers, because this account has no subordinate IDs: {reason}"
            )));
        }
        if let Ok(controllers) = crate::limits::delegation() {
            let has = |name: &str| controllers.iter().any(|c| c == name);
            info["CgroupVersion"] = json!("2");
            info["CgroupDriver"] = json!("cgroupfs");
            for (key, controller) in [
                ("MemoryLimit", "memory"),
                ("SwapLimit", "memory"),
                ("CpuCfsPeriod", "cpu"),
                ("CpuCfsQuota", "cpu"),
                ("CPUShares", "cpu"),
                ("CPUSet", "cpuset"),
                ("PidsLimit", "pids"),
            ] {
                info[key] = json!(has(controller));
            }
        }
        if let Some(release) = kernel_release() {
            info["KernelVersion"] = json!(release);
        }
        if let Some(cpus) = measurement(libc::_SC_NPROCESSORS_ONLN) {
            info["NCPU"] = json!(cpus);
        }
        if let Some(bytes) = measurement(libc::_SC_PHYS_PAGES)
            .and_then(|pages| pages.checked_mul(measurement(libc::_SC_PAGESIZE)?))
        {
            info["MemTotal"] = json!(bytes);
        }
        Ok(Http(200, info))
    }
}
