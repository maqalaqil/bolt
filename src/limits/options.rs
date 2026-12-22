//! Command-line and Docker API spellings of the resource limits.
use super::{Limits, Ulimit, DEFAULT_PERIOD};
use anyhow::{ensure, Context, Result};
use serde_json::{Map, Value};

/// A size such as 512m, 1.5g or plain bytes, as Docker accepts it.
pub(crate) fn bytes(text: &str) -> Result<u64> {
    let lower = text.trim().to_ascii_lowercase();
    let digits = lower.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let scale = match &lower[digits.len()..] {
        "" | "b" => 1u64,
        "k" | "kb" | "kib" => 1 << 10,
        "m" | "mb" | "mib" => 1 << 20,
        "g" | "gb" | "gib" => 1 << 30,
        "t" | "tb" | "tib" => 1 << 40,
        _ => anyhow::bail!("invalid size {text:?}, use for example 512m or 1g"),
    };
    let number: f64 = digits
        .trim_end()
        .parse()
        .with_context(|| format!("invalid size {text:?}, use for example 512m or 1g"))?;
    let size = number * scale as f64;
    ensure!(
        size.is_finite() && (0.0..9.2e18).contains(&size),
        "invalid size {text:?}"
    );
    Ok(size as u64)
}

const FLAGS: [&str; 15] = [
    "--memory",
    "-m",
    "--memory-mb",
    "--memory-swap",
    "--memory-reservation",
    "--pids-limit",
    "--cpus",
    "--cpu-quota",
    "--cpu-period",
    "--cpu-shares",
    "-c",
    "--cpuset-cpus",
    "--cpuset-mems",
    "--ulimit",
    "--shm-size",
];

/// Handle one `bolt run` flag in either form. Returns false for other flags.
pub(crate) fn option(
    limits: &mut Limits,
    flag: &str,
    next: &mut dyn FnMut() -> Result<String>,
) -> Result<bool> {
    let (key, inline) = match flag.split_once('=') {
        Some((key, value)) => (key, Some(value.to_owned())),
        None => (flag, None),
    };
    if !FLAGS.contains(&key) {
        return Ok(false);
    }
    let value = match inline {
        Some(value) => value,
        None => next()?,
    };
    let number = |text: &str| -> Result<u64> {
        let n: u64 = text
            .parse()
            .with_context(|| format!("invalid {key} value {text:?}"))?;
        ensure!(n > 0, "{key} must be positive");
        Ok(n)
    };
    match key {
        "--memory" | "-m" => limits.memory = Some(bytes(&value)?),
        "--memory-mb" => {
            limits.memory = Some(
                number(&value)?
                    .checked_mul(1 << 20)
                    .context("--memory-mb is too large")?,
            )
        }
        "--memory-swap" if value == "-1" => limits.memory_swap = Some(-1),
        "--memory-swap" => limits.memory_swap = Some(i64::try_from(bytes(&value)?)?),
        "--memory-reservation" => limits.reservation = Some(bytes(&value)?),
        "--pids-limit" if value == "-1" => limits.pids = None,
        "--pids-limit" => limits.pids = Some(number(&value)?),
        "--cpus" => {
            ensure!(
                limits.cpu_period.is_none() && limits.cpu_quota.is_none(),
                "choose --cpus or --cpu-quota and --cpu-period"
            );
            limits.set_cpus(value.parse().context("invalid --cpus value")?)?;
        }
        "--cpu-quota" => limits.cpu_quota = Some(number(&value)?),
        "--cpu-period" => limits.cpu_period = Some(number(&value)?),
        "--cpu-shares" | "-c" => limits.cpu_shares = Some(number(&value)?),
        "--cpuset-cpus" => limits.cpuset_cpus = Some(value),
        "--cpuset-mems" => limits.cpuset_mems = Some(value),
        "--ulimit" => limits.ulimits.push(Ulimit::parse(&value)?),
        "--shm-size" => limits.shm = Some(bytes(&value)?),
        _ => unreachable!("every flag is listed above"),
    }
    Ok(true)
}

/// HostConfig fields handled by parse_host.
pub(crate) const HOST_FIELDS: [&str; 12] = [
    "Memory",
    "MemorySwap",
    "MemoryReservation",
    "NanoCpus",
    "CpuPeriod",
    "CpuQuota",
    "CpuShares",
    "CpusetCpus",
    "CpusetMems",
    "PidsLimit",
    "Ulimits",
    "ShmSize",
];

/// Read HostConfig after unset fields were removed. `docker update` sends
/// the same names.
pub(crate) fn parse_host(host: &Map<String, Value>, limits: &mut Limits) -> Result<()> {
    let number = |key: &str| -> Result<Option<u64>> {
        host.get(key)
            .map(|v| {
                v.as_u64()
                    .filter(|n| *n > 0)
                    .with_context(|| format!("{key} must be a positive integer"))
            })
            .transpose()
    };
    let text = |key: &str| -> Result<Option<String>> {
        host.get(key)
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .with_context(|| format!("{key} must be a string"))
            })
            .transpose()
    };
    if let Some(memory) = number("Memory")? {
        limits.memory = Some(memory);
    }
    if let Some(value) = host.get("MemorySwap") {
        limits.memory_swap = Some(
            value
                .as_i64()
                .filter(|n| *n >= -1)
                .context("MemorySwap must be an integer in bytes or -1")?,
        );
    }
    if let Some(low) = number("MemoryReservation")? {
        limits.reservation = Some(low);
    }
    if let Some(pids) = number("PidsLimit")? {
        limits.pids = Some(pids);
    }
    let period = number("CpuPeriod")?;
    if let Some(nano) = number("NanoCpus")? {
        ensure!(
            period.is_none() && !host.contains_key("CpuQuota"),
            "choose NanoCpus or CpuQuota and CpuPeriod"
        );
        // One quota microsecond of a 100 ms period is 10000 billionths.
        ensure!(nano % 10_000 == 0, "NanoCpus must be a multiple of 10000");
        limits.set_cpus(nano as f64 / 1e9)?;
    }
    if let Some(period) = period {
        limits.cpu_period = Some(period);
    }
    if host.get("CpuQuota").is_some_and(|value| *value == -1) {
        limits.cpu_quota = None;
    } else if let Some(quota) = number("CpuQuota")? {
        limits.cpu_quota = Some(quota);
        // Keep an explicit quota in microseconds through inspect. Converting
        // arbitrary quotas back to NanoCpus can overflow and lose the limit.
        limits.cpu_period.get_or_insert(DEFAULT_PERIOD);
    }
    if let Some(shares) = number("CpuShares")? {
        limits.cpu_shares = Some(shares);
    }
    if let Some(cpus) = text("CpusetCpus")? {
        limits.cpuset_cpus = Some(cpus);
    }
    if let Some(mems) = text("CpusetMems")? {
        limits.cpuset_mems = Some(mems);
    }
    if let Some(size) = number("ShmSize")? {
        limits.shm = Some(size);
    }
    if let Some(list) = host.get("Ulimits") {
        limits.ulimits = serde_json::from_value(list.clone())
            .context("Ulimits must be an array of Name, Soft and Hard")?;
    }
    Ok(())
}

impl Limits {
    /// The inspect fields, in Docker's units.
    pub(crate) fn describe(&self, host: &mut Map<String, Value>) {
        let default_period = self.cpu_period.is_none();
        let quota = self.cpu_quota.unwrap_or(0);
        let nano = if default_period {
            quota * (1_000_000_000 / DEFAULT_PERIOD)
        } else {
            0
        };
        let swap = self
            .memory_swap
            .or(self.memory.map(|m| (m as i64).saturating_mul(2)));
        for (key, value) in [
            ("Memory", self.memory.unwrap_or(0).into()),
            ("MemorySwap", swap.unwrap_or(0).into()),
            ("MemoryReservation", self.reservation.unwrap_or(0).into()),
            ("NanoCpus", Value::from(nano)),
            ("CpuQuota", if default_period { 0 } else { quota }.into()),
            ("CpuPeriod", self.cpu_period.unwrap_or(0).into()),
            ("CpuShares", self.cpu_shares.unwrap_or(0).into()),
            (
                "CpusetCpus",
                self.cpuset_cpus.as_deref().unwrap_or("").into(),
            ),
            (
                "CpusetMems",
                self.cpuset_mems.as_deref().unwrap_or("").into(),
            ),
            ("PidsLimit", self.pids.into()),
            ("ShmSize", self.shm.unwrap_or(64 << 20).into()),
            ("Ulimits", serde_json::json!(self.ulimits)),
        ] {
            host.insert(key.into(), value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sizes_use_docker_suffixes() {
        for (text, expected) in [
            ("1048576", 1 << 20),
            ("512b", 512),
            ("64m", 64 << 20),
            ("64MB", 64 << 20),
            ("1.5GiB", 3 << 29),
            ("2T", 2 << 40),
        ] {
            assert_eq!(bytes(text).unwrap(), expected, "{text}");
        }
        for text in [
            "",
            "m",
            "-1",
            "1x",
            "1ib",
            "nan",
            "inf",
            "1e300",
            "9223372036854775808g",
        ] {
            assert!(bytes(text).is_err(), "{text}");
        }
    }

    #[test]
    fn flags_take_both_forms_and_leave_others_alone() {
        let mut limits = Limits::default();
        let mut next = || Ok("256m".to_owned());
        assert!(option(&mut limits, "--memory", &mut next).unwrap());
        assert!(option(&mut limits, "--memory-swap=-1", &mut next).unwrap());
        assert!(option(&mut limits, "--ulimit=nofile=64:128", &mut next).unwrap());
        assert!(!option(&mut limits, "--mount", &mut next).unwrap());
        assert!(!option(&mut limits, "--unknown=1", &mut next).unwrap());
        assert_eq!(
            (limits.memory, limits.memory_swap),
            (Some(256 << 20), Some(-1))
        );
        assert_eq!((limits.ulimits[0].soft, limits.ulimits[0].hard), (64, 128));
        for flag in ["--cpus=0", "--pids-limit=0", "--cpu-shares=x"] {
            assert!(option(&mut limits, flag, &mut next).is_err(), "{flag}");
        }
        option(&mut limits, "--cpu-quota=5000", &mut next).unwrap();
        assert!(option(&mut limits, "--cpus=1", &mut next).is_err());
    }

    #[test]
    fn host_config_round_trips_through_inspect() {
        let host = json!({
            "Memory":64 << 20, "MemorySwap":-1, "MemoryReservation":1 << 20,
            "NanoCpus":375_000_000, "CpuShares":512, "CpusetCpus":"0", "CpusetMems":"0",
            "PidsLimit":8, "ShmSize":1 << 20, "CpuQuota":0, "CpuPeriod":0,
            "Ulimits":[{"Name":"core","Hard":0,"Soft":0}]
        });
        let mut body = host.clone();
        body.as_object_mut().unwrap().retain(|_, v| *v != 0);
        let mut limits = Limits::default();
        parse_host(body.as_object().unwrap(), &mut limits).unwrap();
        let mut shown = Map::new();
        limits.describe(&mut shown);
        assert_eq!(Value::Object(shown), host);
    }
}
