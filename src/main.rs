#[cfg(not(target_os = "linux"))]
compile_error!("Bolt needs a Linux kernel. On other hosts, build and run inside a Linux VM.");
mod api;
mod bench;
mod build;
mod builder;
mod cli;
mod client;
mod cluster;
mod compose;
mod config;
mod cri;
mod doctor;
mod domains;
mod exec;
mod files;
#[cfg(test)]
mod fuzz;
mod health;
mod image;
mod limits;
mod logfile;
mod migrate;
mod mounts;
mod network;
mod oci;
mod pool;
mod registry;
mod relay;
mod runtime;
mod scan;
mod snapshot;
mod supervisor;
use anyhow::{bail, ensure, Context, Result};
use runtime::{capabilities, Job};
use std::{
    env,
    ffi::OsString,
    io::{self, IsTerminal},
    path::{Path, PathBuf},
    process::ExitCode,
};

const HELP: &str = "Bolt — rootless Linux containers for long-running applications and one-off jobs
  bolt import [--if-absent] <tag> <rootfs.tar|rootfs.tar.gz>
  bolt import --from docker|orbstack|kiri|SOCKET [--image NAME]... [--replace]
              [--volumes | --volume NAME...] [--dry-run]
                             Copy images and volumes from another engine
  bolt mcp [options]         Start the bundled Code Mode server over MCP stdio
  bolt mcp --remote PROFILE  Use a dedicated SSH agent profile (read-only by default)
  bolt images | image ls
  bolt image inspect TAG
  bolt image check TAG [TAG ...]
  bolt [image] tag SOURCE TARGET
  bolt rmi [-f] IMAGE... | image prune [-a]
  bolt save [-o FILE] IMAGE... | history IMAGE
  bolt build {-t TAG | -o DIR} [-f FILE] [--build-arg NAME[=VALUE]] [--target STAGE] [--platform linux/ARCH]
             [--secret id=ID,src=FILE] [--ssh default] [--label NAME=VALUE] [--network default|none]
             [--cache-from type=local,src=DIR] [--cache-to type=local,dest=DIR] [--pull]
             [--no-cache | --no-cache-filter STAGE[,STAGE...]] [-q] [--iidfile FILE] [--builder auto|native|buildkit] CONTEXT
  bolt builder status | use auto|native|buildkit | start | stop | install [ARCHIVE]
  bolt volume create [--label KEY[=VALUE]]... [-o KEY=VALUE]... NAME | ls [--filter label=KEY[=VALUE]]...
  bolt volume inspect NAME | rm [-f] NAME... | prune [-a] [-f] [--filter label[!]=KEY[=VALUE]]...
  bolt pull [--lazy | --platform linux/ARCH] IMAGE [TAG] | docker-archive:FILE TAG
  bolt push IMAGE
  bolt search [--limit N] [--filter KEY=VALUE]... TERM
  bolt login [-u USER] [--password-stdin] [REGISTRY] | logout [REGISTRY]
  bolt load [-i FILE]        Load images from a docker save or OCI archive
  bolt snapshot SOURCE NEW_TAG PROGRAM [args...]
  bolt clone SOURCE NEW_TAG [--count N]
  bolt pool [--size N] [--parallel N] [--runs N] [run options] TAG [program [args...]]
  bolt compose [-f FILE]... [-p NAME] [--env-file FILE] [--profile NAME] config [--services | --images | --volumes | --networks | --profiles | --quiet | -q] [--format yaml|json] | build [--print] [--pull] [--no-cache] [--build-arg NAME[=VALUE]]... [SERVICE...] | pull | up [--build] [-d] [--wait] [--wait-timeout SECONDS]
  bolt compose [-f FILE] ps | logs [--tail N] [SERVICE] | down [-t SECONDS]
  bolt run [options] <tag> [program [args...]]
  bolt exec [-i] [-t] [-e NAME=VALUE] [-w PATH] NAME PROGRAM [args...]
  bolt compose [-f FILE] exec [-T | -t] [-i] [-e NAME=VALUE] [-w PATH] SERVICE PROGRAM [args...]
  bolt compose [-f FILE] port SERVICE CONTAINER_PORT[/tcp]
  bolt port NAME [CONTAINER_PORT[/tcp]]
  bolt ps [--json]                       List detached CLI jobs
  bolt update --id ID --restart POLICY NAME  Change a running job’s restart policy
  bolt logs [--id ID] [--tail N] NAME    Read captured output, optionally the last N lines
  bolt stop [-t SECONDS] [--id ID] NAME  Stop a detached job
  bolt inspect [-f FORMAT] NAME... | start NAME... | restart [-t SECONDS] NAME...
  bolt attach [--no-stdin] [--sig-proxy=false] [--detach-keys KEYS] NAME
  bolt kill [-s SIGNAL] NAME... | wait NAME... | rename NAME NEW_NAME | rm [-f] [-v] NAME...
  bolt container ls [-a] [--json] [--wsl]  List Docker API containers
  bolt container action [--wsl] [--auto-remove] --state STATE start|stop|restart ID
  bolt container status [--wsl] ID       API health, restart and limit summary in JSON
  bolt container logs [--json] [--wsl] ID  Last 100 API log lines, up to 32 KiB
  bolt container prune -f [--filter KEY=VALUE]...
  bolt network create [--internal] [--label KEY[=VALUE]]... NAME | ls [-q] | inspect NAME... | rm NAME...
  bolt k8s start [options] | stop | status [--json] | load IMAGE... |
           kubectl [args...] | kubeconfig | delete --force
                             Run a local Kubernetes cluster
  bolt events [--since TIME] [--until TIME] [--filter KEY=VALUE]... | info [-f FORMAT]
                             Manage containers of the Docker API server (bolt serve)
  bolt scan [--json] [--only-fixed] [--fail-on SEVERITY] IMAGE | scan --history [--json] IMAGE
                             Find known vulnerabilities in a local image with Grype
  bolt oci create|start|state|kill|delete|run ...
                             Run OCI bundles for tools that call runc (bolt oci --help)
  bolt domains serve [--http PORT] [--https PORT | --no-https]
                             Open containers at http://NAME.bolt.localhost
  bolt domains set [--http PORT] [--https PORT] | reset
                             Save the ports for bolt domains serve, or show them with no argument
  bolt domains certificate   Print the certificate that browsers need to trust for https
  bolt node serve [--socket PATH]
                             Serve the Kubernetes container runtime API (CRI) for a kubelet
  bolt unshare PROGRAM [args...]         Run a host command with the container ID mapping
  bolt bench [--runs N] [--warmups N] [--network MODE] [--compare SOCKET]... [--json]
                             Measure container start on this machine
  bolt doctor [--json]       Check that Bolt works here and how to fix it
  bolt diag report [-o FILE] Write a report without secrets to attach to a bug
  bolt serve --socket PATH   Concurrent local lifecycle API
    [--allow-bind DIR | --allow-bind-ro DIR]...  Share selected host directories
    [--allow-api-socket]                   Let containers control this engine
    [--api-socket-alias PATH]              VM proxy name, with group access inside the VM
    [--no-standby]          Disable advance preparation of offline jobs
  bolt --version

Import options
  --if-absent           Keep existing tags and pending pulls, skipping the archive

Stop and down options
  -t, --timeout SECONDS  Time after SIGTERM before forcing exit (0–600, default 10)

Run options (before tag)
  -d, --detach          Run under a local supervisor, optionally --name NAME
  --pull WHEN           missing (default), always or never
  --restart POLICY      Detached only. no, on-failure[:N], always or unless-stopped
  --health-cmd CMD      Detached only. Run CMD with /bin/sh -c in the service
  --no-healthcheck      Ignore the health check of the image
  --stop-signal NAME    Detached only. Signal that stops the service (default from the image or TERM)
  --health-interval D   Delay between checks, e.g. 10s
  --health-timeout D    Maximum time for one check
  --health-retries N    Failed checks before marking the service unhealthy
  --health-start-period D    Initial grace period for failures
  --health-start-interval D  Delay between checks during the grace period
  --rm                  Always remove scratch state on exit
  -i, -t                Accepted as in docker run. Input is always connected, and a job
                        started from a terminal gets a terminal of its own
  --network MODE        none (default), loopback, bridge or slirp (outbound)
  -p, --publish [[IP:]H:]C[/udp]  Forward host port H to C, on localhost without IP
  -v, --volume [SRC:]DST[:ro|rw]  Host file or folder, or a volume
  --mount SPEC          type=bind|volume|tmpfs,src=...,dst=...[,readonly]
  --tmpfs DST[:OPTIONS] Files in memory, such as /tmp:size=64m,mode=1777
  --read-only           Make the root filesystem read-only
  --init                Run an init process that reaps processes and passes on signals
  -m, --memory SIZE     Memory limit, e.g. 512m or 2g
  --memory-swap SIZE    Memory and swap together, -1 for unlimited swap
  --memory-reservation SIZE  Memory to protect from reclaim
  --cpus N              CPU quota, e.g. 0.5
  --cpu-quota US, --cpu-period US  The same quota in microseconds
  -c, --cpu-shares N    Relative CPU weight, 1024 by default
  --cpuset-cpus LIST, --cpuset-mems LIST  CPUs and memory nodes, e.g. 0-2,4
  --pids-limit N        Limit on processes and threads
  --ulimit NAME=SOFT[:HARD]  Per-process limit such as nofile=1024, repeatable
  --shm-size SIZE       Size of /dev/shm
  --snapshot TAG        Save filesystem after a successful command
  --scratch-mb N        Write limit in MiB on the overlay (default none)
  -w, --workdir PATH    Override image working directory (fallback /)
  -e, --env NAME=VALUE  Pass a single explicit variable, repeatable
  --entrypoint PATH     Replace image entrypoint and clear default arguments
  -u, --user USER[:GROUP]  Run as an image account or numeric IDs (default root)
  --group-add GROUP     Add a supplementary group by name or ID, repeatable
  --cap-add NAME        Add a Linux capability or ALL, repeatable
  --cap-drop NAME       Drop a Linux capability or ALL, repeatable
  --privileged          All capabilities, host devices, writable /proc and /sys
  --security-opt no-new-privileges  Keep setuid programs from raising privileges
  --security-opt seccomp=FILE|unconfined  Replace or turn off the system call filter
  --security-opt apparmor=PROFILE  Run under an AppArmor profile that the host has loaded
  --security-opt systempaths=unconfined  Show all of /proc and /sys, writable /proc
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
#[derive(Default)]
struct RunOptions {
    detach: bool,
    name: Option<String>,
    restart: Option<supervisor::Restart>,
    health: Option<health::Config>,
    pull: Option<registry::Policy>,
    interactive: bool,
    tty: bool,
    stop_signal: Option<String>,
}

impl RunOptions {
    fn policy(&mut self, key: &str, value: String) -> Result<()> {
        if key == "--restart" {
            ensure!(self.restart.is_none(), "duplicate --restart");
            self.restart = Some(value.parse()?);
            return Ok(());
        }
        if key == "--stop-signal" {
            api::signals::stop(Some(&value), None)?;
            ensure!(self.stop_signal.is_none(), "duplicate --stop-signal");
            self.stop_signal = Some(value);
            return Ok(());
        }
        let probe = self.health.get_or_insert_default();
        let unique = match key {
            "--health-cmd" => probe.test.replace(health::Test::Shell(value)).is_none(),
            "--health-interval" => probe.interval.replace(value).is_none(),
            "--health-timeout" => probe.timeout.replace(value).is_none(),
            "--health-start-period" => probe.start_period.replace(value).is_none(),
            "--health-start-interval" => probe.start_interval.replace(value).is_none(),
            "--health-retries" => {
                ensure!(
                    value.bytes().all(|b| b.is_ascii_digit()),
                    "invalid --health-retries"
                );
                probe
                    .retries
                    .replace(value.parse().context("invalid --health-retries")?)
                    .is_none()
            }
            _ => bail!("unsupported option {key}"),
        };
        ensure!(unique, "duplicate {key}");
        Ok(())
    }

    fn validate(&self, job: &Job) -> Result<health::Declared> {
        ensure!(
            self.detach || self.name.is_none(),
            "--name requires --detach"
        );
        // Only a supervisor can check, restart or stop a container.
        let checked = self.health.as_ref().is_some_and(|health| !health.disable);
        ensure!(
            self.detach || (self.restart.is_none() && self.stop_signal.is_none() && !checked),
            "--restart, --stop-signal and health checks require --detach"
        );
        ensure!(
            !self.detach || job.snapshot.is_none(),
            "cannot detach a snapshot"
        );
        ensure!(
            !self.detach || !(self.interactive || self.tty),
            "-i and -t need a job in the foreground. Open a shell in a detached one with bolt exec -it"
        );
        ensure!(
            !self.tty || job.snapshot.is_none(),
            "a snapshot job has no terminal of its own"
        );
        match &self.health {
            Some(config) => config.declare(|s| Ok(s.to_owned())),
            None => Ok(Default::default()),
        }
    }
}

fn job_from(args: Vec<OsString>) -> Result<(String, Job)> {
    parse_job(args, None)
}
fn parse_job(args: Vec<OsString>, mut run: Option<&mut RunOptions>) -> Result<(String, Job)> {
    let mut job = Job {
        restart_layer: None,
        user: Default::default(),
        groups: vec![],
        privileges: Default::default(),
        args: vec![],
        env: vec![],
        cwd: OsString::new(),
        entrypoint: None,
        clear_cmd: false,
        hostname: "bolt".into(),
        scratch_mb: None,
        disk: None,
        read_only: false,
        init: false,
        trace: false,
        limits: limits::Limits::default(),
        snapshot: None,
        mounts: Vec::new(),
        prepared: Vec::new(),
        network: network::Mode::default(),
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
            "--rm" => {}
            "-i" | "--interactive" | "-t" | "--tty" | "-it" | "-ti" => {
                let opts = run.as_mut().context("-i and -t require bolt run")?;
                opts.interactive |= flag.contains('i');
                opts.tty |= flag != "-i" && flag != "--interactive";
            }
            "--no-healthcheck" => {
                run.as_mut()
                    .context("--no-healthcheck requires bolt run")?
                    .health
                    .get_or_insert_default()
                    .disable = true
            }
            "-d" | "--detach" => run.as_mut().context("detach requires bolt run")?.detach = true,
            key if key == "--restart"
                || key.starts_with("--restart=")
                || key == "--stop-signal"
                || key.starts_with("--stop-signal=")
                || key.starts_with("--health-") =>
            {
                let opts = run
                    .as_mut()
                    .context("service options require bolt run -d")?;
                let (key, raw) = match key.split_once('=') {
                    Some((key, raw)) => (key, raw.to_owned()),
                    None => (key, value()?),
                };
                opts.policy(key, raw)?;
            }
            key if key == "--pull" || key.starts_with("--pull=") => {
                let policy = match key.split_once('=') {
                    Some((_, policy)) => policy.to_owned(),
                    None => value()?,
                };
                let opts = run.as_mut().context("--pull requires bolt run")?;
                ensure!(
                    opts.pull.replace(policy.parse()?).is_none(),
                    "duplicate --pull"
                );
            }
            "--name" => {
                let name = value()?;
                mounts::validate_name(&name)?;
                ensure!(
                    run.as_mut()
                        .context("--name requires bolt run")?
                        .name
                        .replace(name)
                        .is_none(),
                    "duplicate job name"
                );
            }
            "--network" => job.network.set(&value()?)?,
            key if key.starts_with("--network=") => job.network.set(&key[10..])?,
            "-p" | "--publish" => job.network.publish(&value()?)?,
            "-v" | "--volume" => job.mounts.push(mounts::parse_cli(&value()?)?),
            "--tmpfs" => job.mounts.push(mounts::parse_tmpfs(&value()?)?),
            key if key.starts_with("--tmpfs=") => job.mounts.push(mounts::parse_tmpfs(&key[8..])?),
            "--mount" => job.mounts.push(mounts::parse_long(&value()?)?),
            key if key.starts_with("--mount=") => job.mounts.push(mounts::parse_long(&key[8..])?),
            key if key.starts_with("--volume=") => job.mounts.push(mounts::parse_cli(&key[9..])?),
            key if key.starts_with("--publish=") => job.network.publish(&key[10..])?,
            key if key == "--entrypoint" || key.starts_with("--entrypoint=") => {
                ensure!(job.entrypoint.is_none(), "duplicate --entrypoint");
                let path = if let Some(raw) = key.strip_prefix("--entrypoint=") {
                    raw.to_owned()
                } else {
                    value()?
                };
                job.clear_cmd = true;
                job.entrypoint = Some(if path.is_empty() {
                    Vec::new()
                } else {
                    vec![path.into()]
                });
            }
            "--trace" => job.trace = true,
            "--snapshot" => {
                let name = value()?;
                image::name::validate_new(&name)?;
                job.snapshot = Some(name);
            }
            "--read-only" => job.read_only = true,
            "--init" => job.init = true,
            "-u" | "--user" => {
                ensure!(job.user.as_str().is_empty(), "duplicate --user");
                let user = value()?;
                ensure!(!user.is_empty(), "expected a user");
                job.user = config::User::parse(&user)?;
            }
            "--group-add" => job.groups.push(config::group(&value()?)?),
            key if key.starts_with("--group-add=") => job.groups.push(config::group(&key[12..])?),
            "--cap-add" => job.privileges.add.push(capabilities::name(&value()?)?),
            "--cap-drop" => job.privileges.drop.push(capabilities::name(&value()?)?),
            "--security-opt" => job.privileges.security_file(&value()?)?,
            "--privileged" => job.privileges.privileged = true,
            key if key.starts_with("--cap-add=") => {
                job.privileges.add.push(capabilities::name(&key[10..])?)
            }
            key if key.starts_with("--cap-drop=") => {
                job.privileges.drop.push(capabilities::name(&key[11..])?)
            }
            key if key.starts_with("--security-opt=") => {
                job.privileges.security_file(&key[15..])?
            }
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
                let limit = value()?.parse()?;
                ensure!(
                    (1..=65536).contains(&limit),
                    "scratch size must be in 1..=65536 MiB"
                );
                job.scratch_mb = Some(limit);
            }
            "-e" | "--env" => {
                let pair = value()?;
                let (key, v) = pair.split_once('=').context("expected NAME=VALUE")?;
                ensure!(!key.is_empty(), "empty environment name");
                job.env.push((key.into(), v.into()));
            }
            key if key.starts_with('-') => {
                ensure!(
                    limits::option(&mut job.limits, key, &mut value)?,
                    "unsupported option {key}"
                );
            }
            _ => {
                image::name::validate(&flag)?;
                job.args = args.collect();
                ensure!(
                    job.args.first().is_none_or(|s| !s.is_empty()),
                    "empty executable"
                );
                // Validate before a cold lookup can invoke a registry helper.
                job.limits.validate()?;
                if !job.mounts.is_empty() {
                    ensure!(job.snapshot.is_none(), "cannot snapshot a job with mounts");
                    mounts::validate(&job.mounts)?;
                }
                if job.network.bridged() {
                    ensure!(job.snapshot.is_none(), "cannot snapshot a bridged job");
                    mounts::validate_resolver(&job.mounts)?;
                }
                return Ok((flag, job));
            }
        }
    }
}

fn execute() -> Result<i32> {
    let mut args = env::args_os();
    let program = args.next();
    if program.is_some_and(|path| Path::new(&path).file_name() == Some(oci::PROGRAM.as_ref())) {
        return oci::execute(args.collect());
    }
    match args.next().as_deref().and_then(|s| s.to_str()) {
        Some("--version" | "-V" | "version") => println!("bolt {}", env!("CARGO_PKG_VERSION")),
        // Private subprocess entry point for the API. Keeping a separate
        // process preserves the launcher's single-threaded clone contract.
        Some("__identity") => {
            let path = args.next().context("missing record path")?;
            return runtime::identity::hold(path);
        }
        Some("unshare") => return runtime::identity::unshare(&store()?, args),
        Some("__seed") => {
            let tag = args
                .next()
                .and_then(|s| s.into_string().ok())
                .context("missing tag")?;
            let archive = args.next().context("missing starter archive")?;
            ensure!(args.next().is_none(), "unexpected seed argument");
            image::seed(&store()?, &tag, Path::new(&archive))?;
        }
        Some("__build") if args.next().is_none() => return api::build::run(&store()?),
        Some("__grpc") if args.next().is_none() => return api::grpc::run(&store()?),
        Some("__transfer") => {
            return match (args.next(), args.next()) {
                (None, _) => api::transfer::run(&store()?),
                (Some(w), None) if w == api::transfer::warm::WAIT => {
                    api::transfer::run_warm(&store()?)
                }
                _ => anyhow::bail!("usage: bolt __transfer [--wait]"),
            }
        }
        Some("__mount-cleanup") if args.next().is_none() => return api::cleanup::run(),
        Some("__empty-trash") => {
            return image::remove::run_empty(args.map(|a| a.into_string().unwrap_or_default()))
        }
        Some("__view") => {
            return image::view::run(args.map(|a| a.into_string().unwrap_or_default()))
        }
        Some("__purge-volumes") => return mounts::trash::run(&store()?, args.collect()),
        Some(api::writer::COMMAND) if args.next().is_none() => return api::writer::run(),
        Some(files::COMMAND) if args.next().is_none() => return files::run(),
        Some(api::reclaim::COMMAND) if args.next().is_none() => return api::reclaim::run(),
        Some("--resolve-pending") => {
            let tag = args
                .next()
                .and_then(|s| s.into_string().ok())
                .context("missing tag")?;
            let scratch = args.next().context("missing staging directory")?;
            ensure!(args.next().is_none(), "unexpected resolver argument");
            registry::resolve_in(&store()?, &tag, Path::new(&scratch))?;
        }
        Some("build") => return build::execute(&store()?, args.collect()),
        Some("builder") => return builder::execute(&store()?, args.collect()),
        Some("__builder") if args.next().is_none() => return builder::serve(&store()?),
        Some("volume") => return mounts::execute(&store()?, args.collect()),
        Some("load") => return registry::load(&store()?, args.collect()),
        Some("push") => return registry::push(&store()?, args.collect()),
        Some("search") => return registry::search::command(&args.collect::<Vec<_>>()),
        Some("login") => return registry::login::login(args.collect()),
        Some("logout") => return registry::login::logout(args.collect()),
        Some("pull") => return registry::execute(&store()?, args.collect()),
        Some("compose") => return compose::execute(&store()?, args.collect()),
        Some("pool") => return pool::execute(&store()?, args.collect()),
        Some("clone") => return snapshot::branch(&store()?, args.collect()),
        Some("snapshot") => {
            let src = args.next().context("expected source tag")?;
            image::name::validate(src.to_str().context("expected UTF-8 source tag")?)?;
            let dst = args.next().context("expected new tag")?;
            let rest: Vec<_> = args.collect();
            ensure!(
                !rest.is_empty(),
                "specify a program to run, or use bolt clone for an unchanged copy"
            );
            let (name, mut job) = job_from(
                [OsString::from("--snapshot"), dst, src]
                    .into_iter()
                    .chain(rest)
                    .collect(),
            )?;
            let root = registry::resolve(&store()?, &name)?;
            // The dedicated snapshot command names a setup program directly.
            job.entrypoint = Some(vec![]);
            job.clear_cmd = true;
            root.apply(&mut job, false)?;
            return runtime::run(&root, job);
        }
        Some("import") => {
            let mut args = args.peekable();
            if args.peek().is_some_and(migrate::selected) {
                return migrate::execute(&store()?, args.collect());
            }
            let if_absent = args.next_if(|arg| arg == "--if-absent").is_some();
            let tag = args
                .next()
                .and_then(|s| s.into_string().ok())
                .context("missing tag")?;
            let path = args.next().context("missing archive path")?;
            ensure!(args.next().is_none(), "too many arguments");
            let base = store()?;
            match registry::import(&base, &tag, Path::new(&path), if_absent)? {
                Some(digest) => println!("{tag} sha256:{digest}"),
                None => println!("{tag} already exists, skipping import"),
            }
        }
        Some("image") => return registry::image_command(&store()?, args.collect()),
        Some(command @ ("tag" | "images" | "rmi" | "save" | "history")) => {
            let op = match command {
                "images" => "ls",
                "rmi" => "rm",
                other => other,
            };
            return registry::image_command(
                &store()?,
                std::iter::once(OsString::from(op)).chain(args).collect(),
            );
        }
        Some("mcp") => {
            use std::os::unix::process::CommandExt;
            let engine = env::current_exe()?;
            let error = std::process::Command::new(engine.with_file_name("bolt-mcp"))
                .args(args)
                .exec();
            return Err(error).context(
                "could not start the bundled bolt-mcp. Keep it beside bolt (docs/mcp.md)",
            );
        }
        Some("serve") => {
            ensure!(
                args.next().as_deref() == Some(std::ffi::OsStr::new("--socket")),
                "expected --socket PATH"
            );
            let socket = args.next().context("missing socket path")?;
            api::serve(&store()?, Path::new(&socket), args)?;
        }
        Some("relay") => relay::execute(args.collect())?,
        Some("oci") => return oci::execute(args.collect()),
        Some("bench") => return bench::execute(args.collect()),
        Some("doctor") => return doctor::execute(&store()?, args.collect()),
        Some("diag") => return doctor::diag::execute(&store()?, args.collect()),
        Some("exec") => return exec::execute(&store()?, None, args.collect()),
        Some("port") => return supervisor::port(&store()?, None, args),
        Some("ps") => {
            let json = args.next();
            ensure!(
                json.as_ref().is_none_or(|flag| flag == "--json") && args.next().is_none(),
                "usage: bolt ps [--json]"
            );
            return supervisor::list(&store()?, json.is_some());
        }
        Some(action @ ("logs" | "stop" | "update")) => {
            return supervisor::service_request(&store()?, action, args);
        }
        Some("run") => {
            let mut opts = RunOptions::default();
            let (tag, mut job) = parse_job(args.collect(), Some(&mut opts))?;
            let health = opts.validate(&job)?;
            ensure!(
                !opts.tty || (io::stdin().is_terminal() && io::stdout().is_terminal()),
                "-t needs a terminal on standard input and output. Use -i alone for piped input"
            );
            let base = store()?;
            let image = registry::obtain(&base, &tag, opts.pull.unwrap_or_default())?;
            image.apply(&mut job, true)?;
            if job.snapshot.is_none() {
                image.declare_volumes(&mut job)?;
            }
            if opts.detach {
                let name = opts
                    .name
                    .unwrap_or_else(|| format!("bolt-{}", std::process::id()));
                let health = health.complete(image.metadata())?;
                let stop_signal =
                    api::signals::stop(opts.stop_signal.as_deref(), image.metadata())?;
                let task = supervisor::Task {
                    name: &name,
                    identity: Some(supervisor::Identity::new(&tag)?),
                    image: image.root,
                    job,
                    completed: vec![],
                    started: vec![],
                    healthy: vec![],
                    health,
                    stop_signal,
                    stop_grace: supervisor::DEFAULT_GRACE,
                    restart: opts.restart.unwrap_or_default(),
                };
                return supervisor::start(
                    &base,
                    supervisor::Key {
                        name: &format!("run-{name}"),
                        file: None,
                        old_volumes: false,
                    },
                    vec![task],
                    true,
                    None,
                    None,
                    Vec::new(),
                );
            }
            return runtime::run(&image, job);
        }
        Some("help" | "--help" | "-h") | None => println!("{HELP}"),
        Some("domains") => return domains::execute(&store()?, args.collect()),
        Some("k8s") => return cluster::execute(&store()?, args.collect()),
        Some("node") => return cri::execute(&store()?, args.collect()),
        Some("scan") => return scan::execute(&store()?, args.collect()),
        Some(cmd) if cli::handles(cmd) => return cli::execute(&store()?, cmd, args.collect()),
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

    fn detached(s: &str) -> Result<RunOptions> {
        let mut opts = RunOptions::default();
        let (_, job) = parse_job(
            s.split_whitespace().map(OsString::from).collect(),
            Some(&mut opts),
        )?;
        opts.validate(&job)?;
        Ok(opts)
    }

    #[test]
    fn service_flags_accept_both_forms_and_stop_at_the_tag() {
        let opts = detached(
            "--health-cmd=echo=$TOKEN --health-interval 1s --health-timeout=50ms \
             --health-start-period 2s --health-start-interval=10ms --health-retries 2 \
             --restart=on-failure:4 -d demo --restart always",
        )
        .unwrap();
        assert!(opts.restart == Some("on-failure:4".parse().unwrap()));
        assert!(matches!(
            opts.health.unwrap().test,
            Some(health::Test::Shell(s)) if s == "echo=$TOKEN"
        ));
        detached("-d --health-cmd true --restart always demo").unwrap();
        detached("--no-healthcheck demo").unwrap();
        // An image can supply the command. Without one the start fails.
        let opts = detached("-d --health-interval 1s demo").unwrap();
        let own = opts.health.unwrap().declare(|s| Ok(s.to_owned())).unwrap();
        assert!(own.complete(None).is_err());
    }

    #[test]
    fn terminal_flags_belong_to_foreground_jobs() {
        for (flags, tty) in [("-i", false), ("-t", true), ("-it", true), ("-ti", true)] {
            let opts = detached(&format!("{flags} demo sh -i")).unwrap();
            assert_eq!(opts.tty, tty, "{flags}");
        }
        assert!(!detached("--interactive demo").unwrap().tty);
        assert!(detached("--tty demo").unwrap().tty);
        for args in [
            "-d -i demo",
            "-dt demo",
            "-d --tty demo",
            "-it --snapshot new demo",
        ] {
            assert!(detached(args).is_err(), "{args}");
        }
        assert!(parse("-it demo").is_err());
    }

    #[test]
    fn reject_missing_duplicate_or_misplaced_service_flags() {
        for args in [
            "--restart always demo",
            "--health-cmd true demo",
            "-d --restart=always --restart no demo",
            "-d --restart=on-failure:0 demo",
            "-d --health-interval=0s demo",
            "-d --stop-signal TERM --stop-signal=INT demo",
            "-d --stop-signal nope demo",
            "--stop-signal TERM demo",
            "-d --health-cmd true --health-cmd=false demo",
            "-d --health-cmd true --health-timeout=1s --health-timeout 2s demo",
            "-d --health-cmd true --health-retries=-1 demo",
            "-d --health-cmd true --health-retries=0 demo",
            "-d --health-cmd true --health-interval=1 demo",
            "-d --health-cmd true --health-extra 2s demo",
        ] {
            assert!(detached(args).is_err(), "{args}");
        }
        assert!(parse("--restart always demo").is_err());
        assert!(parse("--health-cmd true demo").is_err());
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
            "--cap-add NET foo",
            "--security-opt seccomp=/missing.json foo",
            "--network host foo",
            "--network bridge --snapshot capture foo",
            "--snapshot capture --network slirp foo",
            "--network bridge --network slirp foo",
            "--network slirp -v conf:/etc foo",
            "--network bridge -v conf:/etc/resolv.conf foo",
            "--network none -p 8000:80 foo",
            "-p 8000:80 --network=none foo",
            "-p 256.0.0.1:8000:80 foo",
            "-v cache:/cache --snapshot leak foo",
            "-v cache:/data -v data:/data/ foo",
            "--mount type=bind,src=relative,dst=/data foo",
            "--scratch-mb 0 foo",
            "--memory-mb 8796093022208 foo",
            "--pids-limit 2147483648 foo",
            "--cpus 0.001 foo",
            "--cpus 100001 foo",
            "not/a/Tag",
            "--env foo",
            "-w relative foo",
            "--rm",
        ] {
            assert!(parse(s).is_err(), "{s}");
        }
    }
}
