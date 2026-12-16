//! `bolt pause`, `unpause`, `update`, `top` and `stats`.
use super::{
    args::{Args, Opt},
    container, each, escape,
    format::Format,
    Server,
};
use crate::limits::Limits;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::{
    io::{self, IsTerminal, Write},
    thread,
    time::{Duration, Instant},
};

const REFRESH: Duration = Duration::from_secs(1);
/// Requests that wait for their samples at the same time.
const PARALLEL: usize = 32;

pub(super) fn pause(server: &mut Server, args: Vec<String>, action: &'static str) -> Result<i32> {
    let usage = match action {
        "pause" => "usage: bolt pause CONTAINER [CONTAINER...]",
        _ => "usage: bolt unpause CONTAINER [CONTAINER...]",
    };
    let args = Args::parse(args, usage, &[])?;
    each(args.names(1, usize::MAX)?, |name| {
        server.call("POST", &format!("{}/{action}", container(name)?), None)?;
        Ok(name.to_owned())
    })
}

const LIMITS: [(&str, Option<&str>, &str); 10] = [
    ("--memory", Some("-m"), "Memory"),
    ("--memory-swap", None, "MemorySwap"),
    ("--memory-reservation", None, "MemoryReservation"),
    ("--cpus", None, "NanoCpus"),
    ("--cpu-period", None, "CpuPeriod"),
    ("--cpu-quota", None, "CpuQuota"),
    ("--cpu-shares", Some("-c"), "CpuShares"),
    ("--cpuset-cpus", None, "CpusetCpus"),
    ("--cpuset-mems", None, "CpusetMems"),
    ("--pids-limit", None, "PidsLimit"),
];

pub(super) fn update(server: &mut Server, args: Vec<String>) -> Result<i32> {
    let usage = "usage: bolt update [--memory SIZE] [--memory-swap SIZE|-1] \
                 [--memory-reservation SIZE] [--cpus N] [--cpu-quota MICROSECONDS] \
                 [--cpu-period MICROSECONDS] [--cpu-shares N] [--cpuset-cpus LIST] \
                 [--cpuset-mems LIST] [--pids-limit N|-1] CONTAINER [CONTAINER...]";
    let args = Args::parse(
        args,
        usage,
        &LIMITS.map(|(long, short, _)| Opt::value(long, short)),
    )?;
    let names = args.names(1, usize::MAX)?;
    let body = changes(&args)?;
    each(names, |name| {
        let target = format!("{}/update", container(name)?);
        server.call("POST", &target, Some(&body))?;
        Ok(name.to_owned())
    })
}

/// Only the limits that were named, in the units of the API.
fn changes(args: &Args) -> Result<Value> {
    let mut limits = Limits::default();
    let mut given = Vec::new();
    for (option, _, field) in LIMITS {
        if let Some(value) = args.get(option) {
            crate::limits::option(&mut limits, option, &mut || Ok(value.to_owned()))?;
            given.push((field, value));
        }
    }
    ensure!(!given.is_empty(), "name at least one limit to change");
    let mut all = Map::new();
    limits.describe(&mut all);
    let body: Map<String, Value> = given
        .into_iter()
        .map(|(field, value)| match (field, value) {
            ("PidsLimit", "-1") => (field.to_owned(), json!(-1)),
            // Without a period, a quota is described as a number of CPUs.
            ("CpuQuota", _) => (field.to_owned(), json!(limits.cpu_quota)),
            _ => (field.to_owned(), all[field].clone()),
        })
        .collect();
    Ok(Value::Object(body))
}

pub(super) fn top(server: &mut Server, args: Vec<String>) -> Result<i32> {
    let usage = "usage: bolt top CONTAINER [-ef | aux | -o COLUMN,...]";
    let mut args = args.into_iter();
    let name = args.next().filter(|name| !name.starts_with('-'));
    let name = name.context(usage)?;
    let wanted = args.collect::<Vec<_>>().join(" ");
    let query = match wanted.as_str() {
        "" => String::new(),
        text => format!("?ps_args={}", escape(text)),
    };
    let list = server.call("GET", &format!("{}/top{query}", container(&name)?), None)?;
    let row = |value: &Value| -> Option<Vec<String>> {
        let cells = value.as_array()?.iter();
        cells.map(|cell| cell.as_str().map(str::to_owned)).collect()
    };
    let mut rows = vec![row(&list["Titles"]).context("no column titles")?];
    for process in list["Processes"].as_array().context("no processes")? {
        rows.push(row(process).context("invalid process")?);
    }
    io::stdout().write_all(table(&rows).as_bytes())?;
    Ok(0)
}

/// Columns as wide as their widest cell. The last one is not padded.
fn table(rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = Vec::new();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            let width = cell.chars().count();
            match widths.get_mut(i) {
                Some(widest) => *widest = width.max(*widest),
                None => widths.push(width),
            }
        }
    }
    let mut text = String::new();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if i + 1 == row.len() {
                text.push_str(cell);
            } else {
                text.push_str(&format!("{cell:<width$}   ", width = widths[i]));
            }
        }
        text.push('\n');
    }
    text
}

pub(super) fn stats(server: &mut Server, args: Vec<String>) -> Result<i32> {
    let usage = "usage: bolt stats [--no-stream] [-a] [--format json|TEMPLATE] [CONTAINER...]";
    let options = [
        Opt::flag("--no-stream", None),
        Opt::flag("--all", Some("-a")),
        Opt::value("--format", None),
    ];
    let args = Args::parse(args, usage, &options)?;
    let names = args.names(0, usize::MAX)?;
    ensure!(
        names.is_empty() || !args.has("--all"),
        "choose --all or container names"
    );
    let format = Format::parse(args.get("--format"))?;
    // Names that are wrong from the start are errors. A container that ends
    // later only leaves the list.
    for name in names {
        server.call("GET", &format!("{}/json", container(name)?), None)?;
    }
    let follow = !args.has("--no-stream");
    let redraw = follow && matches!(format, Format::Pretty) && io::stdout().is_terminal();
    loop {
        let started = Instant::now();
        let targets = match names {
            [] => listed(server, args.has("--all"))?,
            names => names.to_vec(),
        };
        let rows = sample(server, &targets)?;
        let mut text = String::new();
        if matches!(format, Format::Pretty) {
            text.push_str(&table(&overview(&rows)));
        } else {
            for row in &rows {
                text.push_str(&format.render(row)?);
                text.push('\n');
            }
        }
        if redraw {
            text.insert_str(0, "\x1b[H\x1b[2J");
        }
        let mut out = io::stdout().lock();
        match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => return Ok(0),
            result => result?,
        }
        if !follow {
            return Ok(0);
        }
        thread::sleep(REFRESH.saturating_sub(started.elapsed()));
    }
}

fn listed(server: &mut Server, all: bool) -> Result<Vec<String>> {
    let list = server.call(
        "GET",
        &format!("containers/json?all={}", u8::from(all)),
        None,
    )?;
    let list = list.as_array().context("expected a list of containers")?;
    list.iter()
        .map(|item| {
            Ok(item["Id"]
                .as_str()
                .context("container without ID")?
                .to_owned())
        })
        .collect()
}

/// The server takes two samples for each container, 100 ms apart, so ask for
/// many at once.
fn sample(server: &Server, targets: &[String]) -> Result<Vec<Value>> {
    let fetch = |name: &String| -> Result<Option<Value>> {
        let target = format!("/v1.44/{}/stats?stream=false", container(name)?);
        let mut connection = server.another();
        let reply = connection.client.send("GET", &target, None)?;
        if reply.status() == 404 {
            return Ok(None);
        }
        let value: Value = serde_json::from_reader(reply.success()?)?;
        Ok(Some(describe(&value)))
    };
    let mut rows = Vec::new();
    for group in targets.chunks(PARALLEL) {
        let found: Vec<_> = thread::scope(|scope| {
            let tasks: Vec<_> = group
                .iter()
                .map(|n| scope.spawn(move || fetch(n)))
                .collect();
            let results = tasks.into_iter().map(|task| task.join());
            results.map(|r| r.expect("sampling thread")).collect()
        });
        for row in found {
            rows.extend(row?);
        }
    }
    Ok(rows)
}

/// Docker's columns under Docker's names.
fn describe(stats: &Value) -> Value {
    let number = |path: &str| stats.pointer(path).and_then(Value::as_u64).unwrap_or(0);
    let grown = |path: &str| {
        let before = number(&format!("/precpu_stats/{path}"));
        number(&format!("/cpu_stats/{path}")).saturating_sub(before) as f64
    };
    let (used, host) = (grown("cpu_usage/total_usage"), grown("system_cpu_usage"));
    let cpu = match host > 0.0 {
        true => used / host * number("/cpu_stats/online_cpus") as f64 * 100.0,
        false => 0.0,
    };
    // Files that nobody uses right now are cache, not memory of the program.
    let cache = number("/memory_stats/stats/inactive_file");
    let memory = number("/memory_stats/usage").saturating_sub(cache);
    let limit = number("/memory_stats/limit");
    let share = match limit {
        0 => 0.0,
        _ => memory as f64 / limit as f64 * 100.0,
    };
    let interfaces = stats["networks"].as_object();
    let traffic = |key: &str| -> u64 {
        let values = interfaces.into_iter().flat_map(|all| all.values());
        values.filter_map(|link| link[key].as_u64()).sum()
    };
    let disk = |wanted: &str| -> u64 {
        let list = stats["blkio_stats"]["io_service_bytes_recursive"].as_array();
        let list = list.into_iter().flatten();
        list.filter(|item| item["op"] == wanted)
            .filter_map(|item| item["value"].as_u64())
            .sum()
    };
    let id = stats["id"].as_str().unwrap_or_default();
    let name = stats["name"].as_str().unwrap_or_default();
    json!({
        "ID": id.get(..12).unwrap_or(id),
        "Container": id,
        "Name": name.trim_start_matches('/'),
        "CPUPerc": format!("{cpu:.2}%"),
        "MemUsage": format!("{} / {}", binary(memory), binary(limit)),
        "MemPerc": format!("{share:.2}%"),
        "NetIO": format!("{} / {}", decimal(traffic("rx_bytes")), decimal(traffic("tx_bytes"))),
        "BlockIO": format!("{} / {}", decimal(disk("read")), decimal(disk("write"))),
        "PIDs": number("/pids_stats/current").to_string(),
    })
}

fn overview(rows: &[Value]) -> Vec<Vec<String>> {
    const COLUMNS: [(&str, &str); 8] = [
        ("CONTAINER ID", "ID"),
        ("NAME", "Name"),
        ("CPU %", "CPUPerc"),
        ("MEM USAGE / LIMIT", "MemUsage"),
        ("MEM %", "MemPerc"),
        ("NET I/O", "NetIO"),
        ("BLOCK I/O", "BlockIO"),
        ("PIDS", "PIDs"),
    ];
    let titles = COLUMNS.map(|(title, _)| title.to_owned()).to_vec();
    let cells = rows.iter().map(|row| {
        let cell = |(_, key): (&str, &str)| row[key].as_str().unwrap_or_default().to_owned();
        COLUMNS.map(cell).to_vec()
    });
    std::iter::once(titles).chain(cells).collect()
}

fn binary(bytes: u64) -> String {
    scaled(bytes, 1024.0, ["B", "KiB", "MiB", "GiB", "TiB"])
}

fn decimal(bytes: u64) -> String {
    scaled(bytes, 1000.0, ["B", "kB", "MB", "GB", "TB"])
}

/// Four significant digits at most, like Docker.
fn scaled(bytes: u64, base: f64, units: [&str; 5]) -> String {
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= base && unit + 1 < units.len() {
        value /= base;
        unit += 1;
    }
    let digits = match value {
        _ if unit == 0 || value >= 1000.0 => 0,
        v if v >= 100.0 => 1,
        v if v >= 10.0 => 2,
        _ => 3,
    };
    let text = format!("{value:.digits$}");
    let text = match digits {
        0 => &text,
        _ => text.trim_end_matches('0').trim_end_matches('.'),
    };
    format!("{text}{}", units[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update_body(list: &[&str]) -> Result<Value> {
        let options = LIMITS.map(|(long, short, _)| Opt::value(long, short));
        let list = list.iter().map(|s| s.to_string()).collect();
        changes(&Args::parse(list, "usage", &options)?)
    }

    #[test]
    fn update_sends_only_the_named_limits() {
        let body = update_body(&["-m", "256m", "--cpus=1.5", "--pids-limit", "-1", "web"]);
        let expected = json!({"Memory": 256 << 20, "NanoCpus": 1_500_000_000, "PidsLimit": -1});
        assert_eq!(body.unwrap(), expected);
        let body = update_body(&["--cpu-quota", "50000", "--memory-swap=-1", "web"]);
        assert_eq!(body.unwrap(), json!({"CpuQuota": 50000, "MemorySwap": -1}));
        for bad in [
            &["web"][..],
            &["--memory", "lots", "web"],
            &["--cpus=0", "web"],
        ] {
            assert!(update_body(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn sizes_and_shares_read_like_docker() {
        assert_eq!(binary(0), "0B");
        assert_eq!(binary(1536), "1.5KiB");
        assert_eq!(binary(123_456_789), "117.7MiB");
        assert_eq!(decimal(1_000_000), "1MB");
        assert_eq!(decimal(999), "999B");
        let row = describe(&json!({
            "id": "0123456789abcdef", "name": "/web",
            "cpu_stats": {"cpu_usage": {"total_usage": 300}, "system_cpu_usage": 2000, "online_cpus": 4},
            "precpu_stats": {"cpu_usage": {"total_usage": 100}, "system_cpu_usage": 1000},
            "memory_stats": {"usage": 3 << 20, "limit": 4 << 20, "stats": {"inactive_file": 1 << 20}},
            "networks": {"eth0": {"rx_bytes": 1000, "tx_bytes": 5}, "eth1": {"rx_bytes": 500}},
            "pids_stats": {"current": 2}
        }));
        assert_eq!(row["ID"], "0123456789ab");
        assert_eq!(row["Name"], "web");
        assert_eq!(row["CPUPerc"], "80.00%");
        assert_eq!(row["MemUsage"], "2MiB / 4MiB");
        assert_eq!(row["MemPerc"], "50.00%");
        assert_eq!(row["NetIO"], "1.5kB / 5B");
        assert_eq!(row["BlockIO"], "0B / 0B");
        // A stopped container has no samples to compare.
        assert_eq!(describe(&json!({}))["CPUPerc"], "0.00%");
    }

    #[test]
    fn tables_align_every_column_but_the_last() {
        let rows = [["PID", "CMD"], ["12345", "sleep 60"]];
        let rows = rows.map(|row| row.map(str::to_owned).to_vec());
        assert_eq!(table(&rows), "PID     CMD\n12345   sleep 60\n");
    }
}
