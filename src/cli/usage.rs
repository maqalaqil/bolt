//! `bolt system df`
use super::Server;
use crate::image::usage::readable;
use anyhow::{ensure, Result};
use serde_json::Value;
use std::collections::HashSet;

struct Row {
    kind: &'static str,
    total: usize,
    active: usize,
    size: u64,
    /// What a prune of everything unused would free.
    free: u64,
}

fn number(value: &Value) -> u64 {
    value.as_u64().unwrap_or(0)
}

fn images(usage: &Value) -> Row {
    let list = usage["Images"].as_array().map_or(&[][..], Vec::as_slice);
    let (used, unused): (Vec<_>, Vec<_>) = list
        .iter()
        .partition(|image| number(&image["Containers"]) > 0);
    // Shared layers stay if anything else needs them, so count only the rest.
    let own = |image: &&Value| number(&image["Size"]) - number(&image["SharedSize"]);
    let size = number(&usage["LayersSize"]);
    let free = if used.is_empty() {
        size
    } else {
        unused.iter().map(own).sum()
    };
    Row {
        kind: "Images",
        total: list.len(),
        active: used.len(),
        size,
        free,
    }
}

fn containers(usage: &Value) -> Row {
    let list = usage["Containers"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let active = list.iter().filter(|one| one["State"] == "running").count();
    let size = |one: &Value| number(&one["SizeRw"]);
    Row {
        kind: "Containers",
        total: list.len(),
        active,
        size: list.iter().map(size).sum(),
        free: list
            .iter()
            .filter(|one| one["State"] != "running")
            .map(size)
            .sum(),
    }
}

fn volumes(usage: &Value) -> Row {
    let list = usage["Volumes"].as_array().map_or(&[][..], Vec::as_slice);
    let size = |one: &Value| number(&one["UsageData"]["Size"]);
    let used: HashSet<usize> = (0..list.len())
        .filter(|at| number(&list[*at]["UsageData"]["RefCount"]) > 0)
        .collect();
    Row {
        kind: "Local Volumes",
        total: list.len(),
        active: used.len(),
        size: list.iter().map(size).sum(),
        free: (0..list.len())
            .filter(|at| !used.contains(at))
            .map(|at| size(&list[at]))
            .sum(),
    }
}

pub(super) fn execute(server: &mut Server, args: Vec<String>) -> Result<i32> {
    ensure!(args.is_empty(), "usage: bolt system df");
    let usage = server.call("GET", "system/df", None)?;
    println!(
        "{:<14} {:>6} {:>7} {:>9} {:>12}",
        "TYPE", "TOTAL", "ACTIVE", "SIZE", "RECLAIMABLE"
    );
    for row in [images(&usage), containers(&usage), volumes(&usage)] {
        println!(
            "{:<14} {:>6} {:>7} {:>9} {:>12}",
            row.kind,
            row.total,
            row.active,
            readable(row.size),
            readable(row.free)
        );
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_unused_files_count_as_reclaimable() {
        let usage = json!({
            "LayersSize": 100,
            "Images": [
                {"Containers": 1, "Size": 60, "SharedSize": 20},
                {"Containers": 0, "Size": 60, "SharedSize": 20}
            ],
            "Containers": [{"State": "running"}, {"State": "exited"}],
            "Volumes": [
                {"UsageData": {"Size": 5, "RefCount": 0}},
                {"UsageData": {"Size": 7, "RefCount": 2}}
            ]
        });
        let row = images(&usage);
        assert_eq!((row.total, row.active, row.size, row.free), (2, 1, 100, 40));
        let row = containers(&usage);
        assert_eq!((row.total, row.active), (2, 1));
        let row = volumes(&usage);
        assert_eq!((row.size, row.free), (12, 5));
        assert_eq!(images(&json!({"LayersSize": 9})).free, 9);
    }
}
