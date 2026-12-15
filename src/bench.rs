//! `bolt bench` measures complete container lifecycles on this machine, with
//! the method of docs/benchmarking.md: the same image layer and command for
//! every engine, untimed warmups, a rotating order, every sample kept, and no
//! result at all if one job fails.
use crate::{
    client::Client,
    doctor::probe::{image, Scratch},
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    env,
    ffi::OsString,
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const API: &str = "/v1.44";
const PROGRAM: &str = "/bin/true";
const USAGE: &str =
    "usage: bolt bench [--runs N] [--warmups N] [--network none|loopback|bridge|slirp] \
                     [--compare SOCKET]... [--json]";

#[derive(Debug, PartialEq)]
struct Options {
    runs: usize,
    warmups: usize,
    network: String,
    compare: Vec<PathBuf>,
    json: bool,
}

impl Options {
    fn parse(args: Vec<OsString>) -> Result<Self> {
        let mut options = Self {
            runs: 100,
            warmups: 5,
            network: "none".into(),
            compare: Vec::new(),
            json: false,
        };
        let mut args = args.into_iter();
        while let Some(flag) = args.next() {
            let mut value = || args.next().context(USAGE);
            let count = |value: OsString| -> Result<usize> {
                let n = value.to_str().and_then(|s| s.parse().ok()).context(USAGE)?;
                ensure!(n <= 100_000, "at most 100000 runs");
                Ok(n)
            };
            match flag.to_str().context(USAGE)? {
                "--json" => options.json = true,
                "--runs" => options.runs = count(value()?)?,
                "--warmups" => options.warmups = count(value()?)?,
                "--compare" => options.compare.push(value()?.into()),
                "--network" => options.network = value()?.into_string().ok().context(USAGE)?,
                _ => bail!(USAGE),
            }
        }
        ensure!(options.runs > 0, "expected at least one run");
        ensure!(
            matches!(
                options.network.as_str(),
                "none" | "loopback" | "bridge" | "slirp"
            ),
            USAGE
        );
        ensure!(
            options.compare.is_empty() || options.network == "none",
            "--compare measures containers without a network"
        );
        Ok(options)
    }
}

/// Our own server in the temporary store. It stops with the benchmark.
struct Server(Child);

impl Server {
    fn start(scratch: &Path, socket: &Path) -> Result<Self> {
        let log = scratch.join("server.log");
        let mut server = Self(
            bolt(scratch)?
                .args(["serve", "--socket"])
                .arg(socket)
                .stdout(Stdio::null())
                .stderr(File::create(&log)?)
                .spawn()?,
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while !socket.exists() {
            let stopped = server.0.try_wait()?.is_some();
            if stopped || Instant::now() > deadline {
                let log = fs::read_to_string(&log).unwrap_or_default();
                bail!("the Bolt server did not start: {}", log.trim());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(server)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // SAFETY: the unreaped child owns this PID.
        unsafe { libc::kill(self.0.id() as libc::pid_t, libc::SIGTERM) };
        let deadline = Instant::now() + Duration::from_secs(5);
        while matches!(self.0.try_wait(), Ok(None)) {
            if Instant::now() > deadline {
                let _ = self.0.kill();
                let _ = self.0.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

struct Engine {
    name: String,
    client: Client,
    create: Vec<u8>,
    samples: Vec<f64>,
    /// Remove the image that this run loaded into another engine.
    loaded: Option<String>,
}

impl Engine {
    fn open(socket: &Path, image: &str) -> Result<Self> {
        let mut client = Client::new(socket, Some(Duration::from_secs(60)));
        let version = client.json("GET", "/version", None)?;
        let name = ["KiriVersion", "BoltVersion", "Version"]
            .iter()
            .find_map(|key| Some((key, version[key].as_str()?)))
            .map(|(key, version)| {
                let engine = match *key {
                    "KiriVersion" => "Kiri",
                    "BoltVersion" => "Bolt",
                    _ => "Docker",
                };
                format!("{engine} {version}")
            })
            .context("the engine reports no version")?;
        let create = json!({
            "Image": image,
            "Cmd": [PROGRAM],
            "HostConfig": {"NetworkMode": "none"},
        });
        Ok(Self {
            name,
            client,
            create: create.to_string().into_bytes(),
            samples: Vec::new(),
            loaded: None,
        })
    }

    /// Open another engine and load the same image layer under a new name.
    fn peer(socket: &Path, image: &str, archive: &[u8]) -> Result<Self> {
        let mut engine = Self::open(socket, image)?;
        let target = format!("{API}/images/load?quiet=1");
        let mut reply = engine
            .client
            .send_bytes("POST", &target, Some(("application/x-tar", archive)))?
            .success()?;
        std::io::copy(&mut reply, &mut std::io::sink())?;
        drop(reply);
        engine.loaded = Some(image.to_owned());
        Ok(engine)
    }

    fn layers(&mut self, image: &str) -> Result<Value> {
        let image = self
            .client
            .json("GET", &format!("{API}/images/{image}/json"), None)?;
        Ok(image["RootFS"]["Layers"].clone())
    }

    fn lifecycle(&mut self) -> Result<f64> {
        let start = Instant::now();
        let mut reply = self
            .client
            .send_bytes(
                "POST",
                &format!("{API}/containers/create"),
                Some(("application/json", &self.create)),
            )?
            .success()?;
        let mut text = Vec::new();
        reply.read_to_end(&mut text)?;
        drop(reply);
        let created: Value = serde_json::from_slice(&text)?;
        let id = created["Id"].as_str().context("no container ID")?;
        ensure!(
            id.bytes().all(|b| b.is_ascii_hexdigit()),
            "unexpected container ID"
        );
        let path = format!("{API}/containers/{id}");
        let result = self.finish(&path);
        if result.is_err() {
            // Leave nothing behind. The first error is the useful one.
            let _ = self.client.json("DELETE", &format!("{path}?force=1"), None);
        }
        result?;
        Ok(start.elapsed().as_secs_f64() * 1e3)
    }

    fn finish(&mut self, path: &str) -> Result<()> {
        self.client.json("POST", &format!("{path}/start"), None)?;
        let wait = format!("{path}/wait?condition=not-running");
        let status = self.client.json("POST", &wait, None)?;
        ensure!(status["StatusCode"] == 0, "the container failed: {status}");
        self.client.json("DELETE", path, None)?;
        Ok(())
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if let Some(image) = self.loaded.take() {
            let target = format!("{API}/images/{image}");
            if let Err(e) = self.client.json("DELETE", &target, None) {
                eprintln!("bolt: remove the image {image} from {}: {e:#}", self.name);
            }
        }
    }
}

fn bolt(store: &Path) -> Result<Command> {
    let mut command = Command::new(env::current_exe()?);
    command.env("BOLT_HOME", store).stdin(Stdio::null());
    Ok(command)
}

/// Time the whole command, from starting the program until it has exited.
fn command(store: &Path, network: &str) -> Result<f64> {
    let mut command = bolt(store)?;
    command.args(["run", "--network", network, "bench", PROGRAM]);
    command.stdout(Stdio::null()).stderr(Stdio::piped());
    let start = Instant::now();
    let out = command.output()?;
    let took = start.elapsed().as_secs_f64() * 1e3;
    ensure!(
        out.status.success(),
        "bolt run failed ({}): {}",
        out.status,
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(took)
}

/// A docker-save archive with exactly the layer that Bolt imported.
fn docker_archive(layer: &[u8], name: &str) -> Result<Vec<u8>> {
    let arch = match env::consts::ARCH {
        "aarch64" => "arm64",
        _ => "amd64",
    };
    let digest = format!("{:x}", Sha256::digest(layer));
    let config = json!({
        "architecture": arch,
        "os": "linux",
        "config": {"Cmd": [PROGRAM]},
        "rootfs": {"type": "layers", "diff_ids": [format!("sha256:{digest}")]},
        "history": [{"created_by": "bolt bench"}],
    })
    .to_string();
    let config_name = format!("{:x}.json", Sha256::digest(config.as_bytes()));
    let layer_name = format!("{digest}/layer.tar");
    let manifest = json!([{
        "Config": config_name, "RepoTags": [name], "Layers": [layer_name],
    }])
    .to_string();
    let mut tar = tar::Builder::new(Vec::new());
    for (name, data) in [
        ("manifest.json", manifest.as_bytes()),
        (&config_name, config.as_bytes()),
        (&layer_name, layer),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o644);
        header.set_size(data.len() as u64);
        tar.append_data(&mut header, name, data)?;
    }
    Ok(tar.into_inner()?)
}

/// Median, then nearest-rank percentiles, as in docs/benchmarking.md.
fn summary(samples: &[f64]) -> Value {
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    let n = sorted.len();
    let rank = |percent: usize| sorted[(n * percent).div_ceil(100) - 1];
    json!({
        "median_ms": (sorted[(n - 1) / 2] + sorted[n / 2]) / 2.0,
        "p95_ms": rank(95),
        "p99_ms": rank(99),
        "max_ms": sorted[n - 1],
        "samples_ms": samples,
    })
}

fn load() -> Option<f64> {
    let text = fs::read_to_string("/proc/loadavg").ok()?;
    text.split_whitespace().next()?.parse().ok()
}

struct Row {
    name: String,
    covers: &'static str,
    samples: Vec<f64>,
}

fn measure(options: &Options) -> Result<Vec<Row>> {
    let scratch = Scratch::new("bench")?;
    let store = &scratch.0;
    let layer = image()?;
    let archive = store.join("image.tar");
    fs::write(&archive, &layer)?;
    let out = bolt(store)?
        .args(["import", "bench"])
        .arg(&archive)
        .output()?;
    ensure!(
        out.status.success(),
        "cannot prepare the test image: {}. Run bolt doctor",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    let mut samples = Vec::with_capacity(options.runs);
    for n in 0..options.warmups + options.runs {
        let took = command(store, &options.network)?;
        if n >= options.warmups {
            samples.push(took);
        }
    }
    let mut rows = vec![Row {
        name: format!("bolt run --network {}", options.network),
        covers: "the whole command",
        samples,
    }];
    if options.network == "none" {
        rows.extend(lifecycles(options, store, &layer)?);
    }
    Ok(rows)
}

fn lifecycles(options: &Options, store: &Path, layer: &[u8]) -> Result<Vec<Row>> {
    let socket = store.join("bench.sock");
    let _server = Server::start(store, &socket)?;
    let mut engines = vec![Engine::open(&socket, "bench")?];
    let mut token = [0; 6];
    File::open("/dev/urandom")?.read_exact(&mut token)?;
    for (n, peer) in options.compare.iter().enumerate() {
        let hex: String = token.iter().map(|b| format!("{b:02x}")).collect();
        let name = format!("bolt-bench:{hex}{n}");
        let archive = docker_archive(layer, &name)?;
        let mut engine = Engine::peer(peer, &name, &archive)
            .with_context(|| format!("comparing with {}", peer.display()))?;
        let expected = json!([format!("sha256:{:x}", Sha256::digest(layer))]);
        ensure!(
            engine.layers(&name)? == expected,
            "{} changed the test image",
            engine.name
        );
        engines.push(engine);
    }
    for n in 0..options.warmups + options.runs {
        // Every engine goes first equally often.
        for k in 0..engines.len() {
            let at = (n + k) % engines.len();
            let engine = &mut engines[at];
            let took = engine
                .lifecycle()
                .with_context(|| format!("measuring {}", engine.name))?;
            if n >= options.warmups {
                engine.samples.push(took);
            }
        }
    }
    Ok(engines
        .iter_mut()
        .map(|engine| Row {
            name: format!("{} API", engine.name),
            covers: "create, start, wait, remove",
            samples: std::mem::take(&mut engine.samples),
        })
        .collect())
}

pub fn execute(args: Vec<OsString>) -> Result<i32> {
    let options = Options::parse(args)?;
    let cpus = std::thread::available_parallelism().map_or(1, usize::from);
    let before = load();
    let rows = measure(&options)?;
    if options.json {
        let results: Vec<_> = rows
            .iter()
            .map(|row| {
                let mut value = summary(&row.samples);
                value["name"] = json!(row.name);
                value["covers"] = json!(row.covers);
                value
            })
            .collect();
        let report = json!({
            "runs": options.runs,
            "warmups": options.warmups,
            "network": options.network,
            "cpus": cpus,
            "load_before": before,
            "results": results,
        });
        println!("{report}");
        return Ok(0);
    }
    println!(
        "{} runs after {} warmups, one at a time. Milliseconds, lower is better.\n",
        options.runs, options.warmups
    );
    println!(
        "{:<32} {:>8} {:>8} {:>8} {:>8}  each run covers",
        "", "median", "p95", "p99", "max"
    );
    for row in &rows {
        let stats = summary(&row.samples);
        let ms = |key: &str| stats[key].as_f64().unwrap_or_default();
        println!(
            "{:<32} {:>8.2} {:>8.2} {:>8.2} {:>8.2}  {}",
            row.name,
            ms("median_ms"),
            ms("p95_ms"),
            ms("p99_ms"),
            ms("max_ms"),
            row.covers
        );
    }
    println!(
        "\nThe container runs a built-in program that exits at once, so this is the cost of the \
         engine alone.\nCompare only rows that cover the same steps. Use --json to keep every sample."
    );
    if before.is_some_and(|load| load > cpus as f64 / 2.0) {
        eprintln!(
            "bolt: this machine was busy before the test. Close other work and run it again."
        );
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Options> {
        Options::parse(text.split_whitespace().map(OsString::from).collect())
    }

    #[test]
    fn percentiles_use_nearest_rank_and_keep_every_sample() {
        let samples: Vec<f64> = (1..=100).rev().map(f64::from).collect();
        let stats = summary(&samples);
        assert_eq!(stats["median_ms"], 50.5);
        assert_eq!(stats["p95_ms"], 95.0);
        assert_eq!(stats["p99_ms"], 99.0);
        assert_eq!(stats["max_ms"], 100.0);
        assert_eq!(stats["samples_ms"].as_array().unwrap().len(), 100);
        assert_eq!(summary(&[3.0])["p99_ms"], 3.0);
    }

    #[test]
    fn options_are_checked_before_anything_runs() {
        assert_eq!(parse("").unwrap().runs, 100);
        let options = parse("--runs 3 --warmups 0 --compare /run/a.sock --json").unwrap();
        assert_eq!((options.runs, options.warmups), (3, 0));
        assert_eq!(options.compare, [PathBuf::from("/run/a.sock")]);
        for bad in [
            "--runs 0",
            "--runs",
            "--runs x",
            "--runs 1000000",
            "--network host",
            "--network bridge --compare /run/a.sock",
            "--fast",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
