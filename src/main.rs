#[cfg(not(target_os = "linux"))]
compile_error!("Bolt needs a Linux kernel. On other hosts, build and run inside a Linux VM.");
mod api;
mod image;
mod runtime;
use anyhow::{bail, ensure, Context, Result};
use runtime::Job;
use std::{
    env,
    ffi::OsString,
    path::{Path, PathBuf},
    process::ExitCode,
};

const HELP: &str = "Bolt — rootless Linux containers for disposable jobs
  bolt import <tag> <rootfs.tar|rootfs.tar.gz>
  bolt images
  bolt run [options] <tag> [program [args...]]
  bolt serve --socket PATH   Local lifecycle API for one client at a time
  bolt --version

Run options (before tag)
  --rm                  Always remove scratch state on exit
  --network none        Only isolated networking is supported
  --read-only           Make the root filesystem read-only
  --scratch-mb N        Write limit in MiB on the overlay (default 128)
  -w, --workdir PATH    Working directory inside the image (default /)
  -e, --env NAME=VALUE  Pass a single explicit variable, repeatable
  --hostname NAME       Container hostname (default bolt)
  --trace               Show elapsed time for launch stages

Use trusted, flattened, native-architecture root filesystems only.
BOLT_HOME selects the store (default $HOME/.local/share/bolt).";

fn store() -> Result<PathBuf> {
    if let Some(p) = env::var_os("BOLT_HOME") {
        ensure!(!p.is_empty(), "empty BOLT_HOME");
        return Ok(PathBuf::from(p));
    }
    Ok(
        PathBuf::from(env::var_os("HOME").context("set BOLT_HOME or HOME")?)
            .join(".local/share/bolt"),
    )
}
fn job_from(args: Vec<OsString>) -> Result<(String, Job)> {
    let mut job = Job {
        args: vec![],
        env: vec![],
        cwd: "/".into(),
        hostname: "bolt".into(),
        scratch_mb: 128,
        read_only: false,
        trace: false,
    };
    let mut args = args.into_iter();
    loop {
        let flag = args
            .next()
            .context("missing image tag")?
            .into_string()
            .map_err(|_| anyhow::anyhow!("non-UTF-8 option"))?;
        let mut value = || {
            args.next()
                .and_then(|x| x.into_string().ok())
                .with_context(|| format!("expected a value for {flag}"))
        };
        match flag.as_str() {
            "--rm" | "--network=none" => {}
            "--network" => ensure!(value()? == "none", "only --network none is supported"),
            "--trace" => job.trace = true,
            "--read-only" => job.read_only = true,
            "--hostname" => {
                job.hostname = value()?;
                ensure!((1..=64).contains(&job.hostname.len()), "invalid hostname");
            }
            "-w" | "--workdir" => {
                job.cwd = value()?.into();
                ensure!(
                    Path::new(&job.cwd).is_absolute(),
                    "workdir must be absolute"
                );
            }
            "--scratch-mb" => {
                job.scratch_mb = value()?.parse()?;
                ensure!(
                    (1..=65536).contains(&job.scratch_mb),
                    "scratch size must be in 1..=65536 MiB"
                );
            }
            "-e" | "--env" => {
                let pair = value()?;
                let (key, v) = pair.split_once('=').context("expected NAME=VALUE")?;
                ensure!(!key.is_empty(), "empty environment name");
                job.env.push((key.into(), v.into()));
            }
            flag if flag.starts_with('-') => bail!("unsupported option {flag}"),
            _ => {
                job.args = args.collect();
                if job.args.is_empty() {
                    job.args.push("/bin/sh".into());
                }
                return Ok((flag, job));
            }
        }
    }
}

fn execute() -> Result<i32> {
    let mut args = env::args_os().skip(1);
    match args.next().as_deref().and_then(|s| s.to_str()) {
        Some("--version" | "-V" | "version") => println!("bolt {}", env!("CARGO_PKG_VERSION")),
        Some("import") => {
            let tag = args
                .next()
                .and_then(|s| s.into_string().ok())
                .context("missing tag")?;
            let path = args.next().context("missing archive path")?;
            ensure!(args.next().is_none(), "too many arguments");
            let base = store()?;
            let digest = image::import(&base, &tag, Path::new(&path))?;
            println!("{tag} sha256:{digest}");
        }
        Some("images") => {
            for (name, digest) in image::list(&store()?)? {
                println!("{name} sha256:{digest}")
            }
        }
        Some("serve") => {
            ensure!(
                args.next().as_deref() == Some(std::ffi::OsStr::new("--socket")),
                "expected --socket PATH"
            );
            let socket = args.next().context("missing socket path")?;
            ensure!(args.next().is_none(), "too many arguments");
            api::serve(&store()?, Path::new(&socket))?;
        }
        Some("run") => {
            let (tag, job) = job_from(args.collect())?;
            let image = image::resolve(&store()?, &tag)?;
            return runtime::run(&image, &job);
        }
        Some("help" | "--help" | "-h") | None => println!("{HELP}"),
        Some(cmd) => bail!("unknown command {cmd:?}. Try bolt --help"),
    }
    Ok(0)
}

fn main() -> ExitCode {
    match execute() {
        Ok(n) => ExitCode::from(n as u8),
        Err(e) => {
            eprintln!("bolt: {e:#}");
            ExitCode::from(125)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(s: &str) -> Result<(String, Job)> {
        job_from(s.split_whitespace().map(OsString::from).collect())
    }
    #[test]
    fn stop_parsing_at_tag() {
        let (tag, job) = parse("--rm --network none -e ABC=x=y foo:1 echo --trace").unwrap();
        assert_eq!(tag, "foo:1");
        assert!(!job.trace);
        assert_eq!(job.args[1], "--trace");
        assert_eq!(job.env[0].1, "x=y");
    }
    #[test]
    fn reject_unimplemented_or_unsafe_flags() {
        for s in [
            "--privileged foo",
            "--network host foo",
            "--scratch-mb 0 foo",
            "--env foo",
            "-w relative foo",
            "--rm",
        ] {
            assert!(parse(s).is_err(), "{s}");
        }
    }
}
