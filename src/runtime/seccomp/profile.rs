//! Custom profiles in Docker's JSON format.
use super::{
    bpf::{self, Arch},
    capabilities_of,
    table::CALLS,
    Compare, Rule, Test, ALLOW, ERRNO, KILL_PROCESS, KILL_THREAD, LOG, TRACE, TRAP,
};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Deserializer};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Profile {
    default_action: String,
    default_errno_ret: Option<u32>,
    #[serde(default, deserialize_with = "nullable")]
    architectures: Vec<String>,
    #[serde(default, deserialize_with = "nullable")]
    arch_map: Vec<Map>,
    #[serde(default, deserialize_with = "nullable")]
    flags: Vec<String>,
    #[serde(default, deserialize_with = "nullable")]
    listener_path: String,
    #[serde(default, deserialize_with = "nullable")]
    syscalls: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Map {
    architecture: String,
    #[serde(default, deserialize_with = "nullable")]
    sub_architectures: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    // Old profiles have one name in each entry.
    #[serde(default, deserialize_with = "nullable")]
    name: String,
    #[serde(default, deserialize_with = "nullable")]
    names: Vec<String>,
    action: String,
    errno_ret: Option<u32>,
    #[serde(default, deserialize_with = "nullable")]
    args: Vec<Argument>,
    #[serde(default, deserialize_with = "nullable")]
    includes: Filter,
    #[serde(default, deserialize_with = "nullable")]
    excludes: Filter,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Argument {
    index: u8,
    value: u64,
    #[serde(default)]
    value_two: u64,
    op: String,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Filter {
    #[serde(default, deserialize_with = "nullable")]
    caps: Vec<String>,
    #[serde(default, deserialize_with = "nullable")]
    arches: Vec<String>,
    #[serde(default, deserialize_with = "nullable")]
    min_kernel: String,
}

/// Go programs write null for an empty list.
fn nullable<'de, D: Deserializer<'de>, T: Default + Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    Ok(Option::deserialize(d)?.unwrap_or_default())
}

/// Compile a profile for a capability set, together with Bolt's own rules.
/// Return the program and the flags for seccomp(2).
pub(super) fn compile(json: &str, caps: u64, extra: &[Rule]) -> Result<(Vec<u64>, u32)> {
    let profile: Profile = serde_json::from_str(json)?;
    ensure!(
        profile.listener_path.is_empty(),
        "listenerPath is not supported"
    );
    let default = action(&profile.default_action, profile.default_errno_ret)?;
    let mut rules = Vec::new();
    for entry in &profile.syscalls {
        rules.extend(entry.rules(default, caps)?);
    }
    rules.extend(extra.iter().cloned());
    let arches = profile.arches()?;
    let flags = profile.flags()?;
    Ok((bpf::compile(&rules, default, &arches)?, flags))
}

fn action(name: &str, errno: Option<u32>) -> Result<u32> {
    let errno = errno.unwrap_or(libc::EPERM as u32);
    ensure!(errno < 4096, "invalid errno {errno}");
    Ok(match name {
        "SCMP_ACT_ALLOW" => ALLOW,
        "SCMP_ACT_LOG" => LOG,
        "SCMP_ACT_ERRNO" => ERRNO | errno,
        "SCMP_ACT_TRACE" => TRACE | errno,
        "SCMP_ACT_TRAP" => TRAP,
        "SCMP_ACT_KILL" | "SCMP_ACT_KILL_THREAD" => KILL_THREAD,
        "SCMP_ACT_KILL_PROCESS" => KILL_PROCESS,
        _ => bail!("unsupported action {name:?}"),
    })
}

impl Profile {
    /// The architectures that may run. Others are killed, as with Docker.
    fn arches(&self) -> Result<Vec<Arch>> {
        ensure!(
            self.architectures.is_empty() || self.arch_map.is_empty(),
            "use either architectures or archMap"
        );
        let name = |arch: Arch| match arch {
            bpf::X86_64 => "SCMP_ARCH_X86_64",
            bpf::I386 => "SCMP_ARCH_X86",
            bpf::ARM64 => "SCMP_ARCH_AARCH64",
            _ => "SCMP_ARCH_ARM",
        };
        let [native, compatible] = bpf::HOST;
        let others = if self.architectures.is_empty() {
            let map = self.arch_map.iter();
            let map = map.filter(|map| map.architecture == name(native));
            map.flat_map(|map| &map.sub_architectures).collect()
        } else {
            ensure!(
                self.architectures.iter().any(|a| a == name(native)),
                "the profile does not include {}",
                name(native)
            );
            self.architectures.iter().collect::<Vec<_>>()
        };
        let both = others.iter().any(|a| *a == name(compatible));
        Ok(if both {
            vec![native, compatible]
        } else {
            vec![native]
        })
    }

    fn flags(&self) -> Result<u32> {
        self.flags.iter().try_fold(0, |flags, name| {
            Ok(flags
                | match name.as_str() {
                    // A container starts with one thread, so there is
                    // nothing to synchronize.
                    "SECCOMP_FILTER_FLAG_TSYNC" => 0,
                    "SECCOMP_FILTER_FLAG_LOG" => 2,
                    "SECCOMP_FILTER_FLAG_SPEC_ALLOW" => 4,
                    _ => bail!("unsupported flag {name:?}"),
                })
        })
    }
}

impl Entry {
    fn rules(&self, default: u32, caps: u64) -> Result<Vec<Rule<'_>>> {
        let action = action(&self.action, self.errno_ret)?;
        ensure!(
            self.name.is_empty() || self.names.is_empty(),
            "use either name or names for a rule"
        );
        let names: Vec<_> = self
            .names
            .iter()
            .chain([&self.name])
            .map(String::as_str)
            .filter(|name| !name.is_empty())
            .collect();
        ensure!(!names.is_empty(), "a rule names no system call");
        // Allowing a call that this version does not know changes nothing,
        // but a rule that should deny it would be lost.
        if action as i32 <= default as i32 {
            for name in &names {
                ensure!(
                    action == default || CALLS.binary_search_by_key(name, |(name, _)| name).is_ok(),
                    "unknown system call {name:?}"
                );
            }
        }
        let tests = self
            .args
            .iter()
            .map(Argument::test)
            .collect::<Result<Vec<_>>>()?;
        // Evaluate both, so that mistakes surface on every host.
        let (included, excluded) = (
            self.includes.matches(caps, true)?,
            self.excludes.matches(caps, false)?,
        );
        if !included || excluded || action == default {
            return Ok(Vec::new());
        }
        // Docker treats repeated conditions on one argument as alternatives.
        let repeated = (0..tests.len()).any(|i| {
            tests[..i]
                .iter()
                .any(|t: &Test| t.argument == tests[i].argument)
        });
        let rule = |tests| Rule {
            names: names.clone(),
            action,
            tests,
        };
        Ok(if repeated {
            tests.into_iter().map(|test| rule(vec![test])).collect()
        } else {
            vec![rule(tests)]
        })
    }
}

impl Argument {
    fn test(&self) -> Result<Test> {
        ensure!(self.index < 6, "invalid argument index {}", self.index);
        let (compare, value, mask) = match self.op.as_str() {
            "SCMP_CMP_NE" => (Compare::NotEqual, self.value, u64::MAX),
            "SCMP_CMP_LT" => (Compare::Less, self.value, u64::MAX),
            "SCMP_CMP_LE" => (Compare::LessOrEqual, self.value, u64::MAX),
            "SCMP_CMP_EQ" => (Compare::Equal, self.value, u64::MAX),
            "SCMP_CMP_GE" => (Compare::GreaterOrEqual, self.value, u64::MAX),
            "SCMP_CMP_GT" => (Compare::Greater, self.value, u64::MAX),
            "SCMP_CMP_MASKED_EQ" => (Compare::Equal, self.value_two & self.value, self.value),
            op => bail!("unsupported comparison {op:?}"),
        };
        Ok(Test {
            argument: self.index,
            compare,
            value,
            mask,
        })
    }
}

impl Filter {
    /// `all` selects Docker's rule for includes: every condition has to
    /// hold. One is enough to exclude a rule. `empty` is its neutral result.
    fn matches(&self, caps: u64, all: bool) -> Result<bool> {
        let mut results = Vec::new();
        for name in &self.caps {
            results.push(capabilities_of(name)? & caps != 0);
        }
        if !self.arches.is_empty() {
            let host = if cfg!(target_arch = "x86_64") {
                "amd64"
            } else {
                "arm64"
            };
            results.push(self.arches.iter().any(|arch| arch == host));
        }
        if !self.min_kernel.is_empty() {
            results.push(kernel()? >= version(&self.min_kernel)?);
        }
        Ok(if all {
            results.iter().all(|result| *result)
        } else {
            results.iter().any(|result| *result)
        })
    }
}

fn version(text: &str) -> Result<(u32, u32)> {
    let mut parts = text.split(|c: char| !c.is_ascii_digit());
    let mut next = || parts.next().and_then(|part| part.parse().ok());
    next()
        .zip(next())
        .with_context(|| format!("invalid kernel version {text:?}"))
}

fn kernel() -> Result<(u32, u32)> {
    // SAFETY: uname fills the buffer with NUL-terminated strings.
    let release = unsafe {
        let mut name: libc::utsname = std::mem::zeroed();
        super::check(libc::uname(&mut name))?;
        std::ffi::CStr::from_ptr(name.release.as_ptr())
            .to_string_lossy()
            .into_owned()
    };
    version(&release)
}
