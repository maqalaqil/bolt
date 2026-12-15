//! Run the compiled `bolt bench` on a host that can start rootless
//! containers: cargo test --test bench -- --ignored
use serde_json::Value;
use std::process::{Command, Output};

fn bench(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bolt"))
        .arg("bench")
        .args(args)
        .env("BOLT_HOME", "/nonexistent/store")
        .output()
        .unwrap()
}

#[test]
#[ignore = "needs a Linux host with unprivileged user namespaces"]
fn measures_both_interfaces_and_reports_every_sample() {
    let out = bench(&["--runs", "5", "--warmups", "1", "--json"]);
    assert!(out.status.success(), "{out:?}");
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let rows = report["results"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{report}");
    assert_eq!(rows[0]["name"], "bolt run --network none");
    assert!(rows[1]["name"].as_str().unwrap().starts_with("Bolt "));
    for row in rows {
        assert_eq!(row["samples_ms"].as_array().unwrap().len(), 5);
        assert!(row["median_ms"].as_f64().unwrap() > 0.0);
        assert!(row["median_ms"].as_f64() <= row["max_ms"].as_f64());
    }

    // A Bolt server cannot load images yet, so use a path with no engine.
    let out = bench(&["--runs", "1", "--compare", "/nonexistent/docker.sock"]);
    assert_eq!(out.status.code(), Some(125), "{out:?}");
    assert!(out.stdout.is_empty(), "printed a partial result: {out:?}");
}
