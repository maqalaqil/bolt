//! Resource use of a project's containers, in Docker's columns.
use super::{commands::Target, engine::Engine, output, state::Container};
use crate::cli::{
    args::{Args, Opt},
    format::Format,
};
use anyhow::{anyhow, Result};
use serde_json::{json, Value as Json};
use std::{
    io::{self, IsTerminal, Write},
    path::Path,
    thread,
};

const HEAD: [&str; 8] = [
    "CONTAINER ID",
    "NAME",
    "CPU %",
    "MEM USAGE / LIMIT",
    "MEM %",
    "NET I/O",
    "BLOCK I/O",
    "PIDS",
];

impl Target<'_> {
    pub fn stats(&self, args: Vec<String>) -> Result<i32> {
        let usage = "usage: bolt compose stats [-a] [--no-stream] [--no-trunc] [--format table|json|TEMPLATE] [SERVICE...]";
        let known = [
            Opt::flag("--all", Some("-a")),
            Opt::flag("--no-stream", None),
            Opt::flag("--no-trunc", None),
            Opt::value("--format", None),
        ];
        let args = Args::parse(args, usage, &known)?;
        let format = args.get("--format").filter(|format| *format != "table");
        let format = format.map(|text| Format::parse(Some(text))).transpose()?;
        let once = args.has("--no-stream");
        loop {
            // Containers come and go while this runs.
            let mut found =
                self.containers(&mut Engine::new(self.base), args.names(0, usize::MAX)?)?;
            if !args.has("--all") {
                found.retain(Container::running);
            }
            let rows = sample(self.base, &found, args.has("--no-trunc"))?;
            if !once && io::stdout().is_terminal() {
                print!("\x1b[H\x1b[J");
            }
            match &format {
                Some(format) => {
                    for row in &rows {
                        println!("{}", format.render(row)?);
                    }
                }
                None => {
                    let fields = [
                        "ID", "Name", "CPUPerc", "MemUsage", "MemPerc", "NetIO", "BlockIO", "PIDs",
                    ];
                    let cell = |row: &Json, field| row[field].as_str().unwrap_or("--").to_owned();
                    let rows: Vec<Vec<String>> = rows
                        .iter()
                        .map(|row| fields.iter().map(|field| cell(row, *field)).collect())
                        .collect();
                    output::table(&HEAD, &rows);
                }
            }
            io::stdout().flush()?;
            if once {
                return Ok(0);
            }
            // The engine measures for about a second. Do not spin if there is
            // nothing to measure.
            if found.iter().all(|c| !c.running()) {
                thread::sleep(std::time::Duration::from_secs(1));
            }
        }
    }
}

fn sample(base: &Path, containers: &[Container], whole: bool) -> Result<Vec<Json>> {
    thread::scope(|scope| {
        let threads: Vec<_> = containers
            .iter()
            .map(|container| {
                scope.spawn(move || -> Result<Json> {
                    let path = container.path("stats?stream=false");
                    let raw = match Engine::new(base).call("GET", &path, None) {
                        Err(e) if super::engine::status(&e) == Some(404) => Json::Null,
                        raw => raw?,
                    };
                    Ok(row(container, &raw, whole))
                })
            })
            .collect();
        threads
            .into_iter()
            .map(|t| {
                t.join()
                    .unwrap_or_else(|_| Err(anyhow!("a worker thread failed")))
            })
            .collect()
    })
}

fn row(container: &Container, raw: &Json, whole: bool) -> Json {
    let number = |value: &Json| value.as_u64().unwrap_or(0);
    let (now, before) = (&raw["cpu_stats"], &raw["precpu_stats"]);
    let used = |stats: &Json| number(&stats["cpu_usage"]["total_usage"]) as f64;
    let system = |stats: &Json| number(&stats["system_cpu_usage"]) as f64;
    let (cpu, total) = (used(now) - used(before), system(now) - system(before));
    let cpus = number(&now["online_cpus"]).max(1) as f64;
    let percent = |part: f64, whole: f64| {
        if part > 0.0 && whole > 0.0 {
            part / whole * 100.0
        } else {
            0.0
        }
    };
    let memory = &raw["memory_stats"];
    // Files that the kernel can drop at any time do not count.
    let cache = number(&memory["stats"]["inactive_file"]);
    let usage = number(&memory["usage"]).saturating_sub(cache);
    let limit = number(&memory["limit"]);
    let network = |field: &str| -> u64 {
        let all = raw["networks"].as_object();
        all.into_iter()
            .flat_map(|all| all.values())
            .map(|one| number(&one[field]))
            .sum()
    };
    let block = |operation: &str| -> u64 {
        let all = raw["blkio_stats"]["io_service_bytes_recursive"].as_array();
        all.into_iter()
            .flatten()
            .filter(|entry| {
                entry["op"]
                    .as_str()
                    .is_some_and(|op| op.eq_ignore_ascii_case(operation))
            })
            .map(|entry| number(&entry["value"]))
            .sum()
    };
    let id = if whole {
        &container.id[..]
    } else {
        container.id.get(..12).unwrap_or(&container.id)
    };
    json!({
        "ID": id,
        "Container": id,
        "Name": container.name,
        "CPUPerc": format!("{:.2}%", percent(cpu, total) * cpus),
        "MemUsage": format!("{} / {}", binary(usage), binary(limit)),
        "MemPerc": format!("{:.2}%", percent(usage as f64, limit as f64)),
        "NetIO": format!("{} / {}", decimal(network("rx_bytes")), decimal(network("tx_bytes"))),
        "BlockIO": format!("{} / {}", decimal(block("read")), decimal(block("write"))),
        "PIDs": number(&raw["pids_stats"]["current"]).to_string(),
    })
}

/// Docker shows four significant digits for memory and three otherwise.
fn binary(bytes: u64) -> String {
    scaled(bytes, 1024.0, ["B", "KiB", "MiB", "GiB", "TiB", "PiB"], 4)
}

pub(super) fn decimal(bytes: u64) -> String {
    scaled(bytes, 1000.0, ["B", "kB", "MB", "GB", "TB", "PB"], 3)
}

fn scaled(bytes: u64, step: f64, units: [&str; 6], digits: usize) -> String {
    let (mut value, mut unit) = (bytes as f64, 0);
    while value >= step && unit + 1 < units.len() {
        value /= step;
        unit += 1;
    }
    let before = if value < 1.0 {
        1
    } else {
        value.log10() as usize + 1
    };
    let text = format!("{value:.*}", digits.saturating_sub(before));
    let text = match text.contains('.') {
        true => text.trim_end_matches('0').trim_end_matches('.'),
        false => &text,
    };
    format!("{text}{}", units[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_like_docker() {
        for (bytes, text) in [
            (0, "0B"),
            (999, "999B"),
            (13_400_000, "13.4MB"),
            (4_260_000, "4.26MB"),
            (103_000_000, "103MB"),
            (2_000_000_000, "2GB"),
        ] {
            assert_eq!(decimal(bytes), text);
        }
        assert_eq!(binary(1_810_432), "1.727MiB");
        assert_eq!(binary(16 << 30), "16GiB");
        assert_eq!(binary(100 << 10), "100KiB");
    }
}
