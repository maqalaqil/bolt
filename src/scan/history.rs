//! Keeps a short record of every completed scan, so that a later look at an
//! image needs neither the scanner nor the image itself.
use crate::{
    api::timestamp,
    image::name::{alternate, canonical, entry},
};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, BufReader, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    time::SystemTime,
};

const DIRECTORY: &str = "scans";
const KEPT: usize = 50;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Record {
    time: String,
    image: String,
    scanner: String,
    /// When the vulnerability database was built, if the scanner says so.
    database: Option<String>,
    only_fixed: bool,
    findings: BTreeMap<String, u64>,
    fixable: u64,
}

// The parts of Grype's JSON report that a record needs. A report can have
// many megabytes, most of which is skipped while reading.
#[derive(Deserialize)]
struct Report {
    matches: Vec<Match>,
    descriptor: Descriptor,
}

#[derive(Deserialize)]
struct Match {
    vulnerability: Vulnerability,
}

#[derive(Deserialize)]
struct Vulnerability {
    #[serde(default)]
    severity: String,
    #[serde(default)]
    fix: Fix,
}

#[derive(Default, Deserialize)]
struct Fix {
    #[serde(default)]
    state: String,
}

#[derive(Deserialize)]
struct Descriptor {
    version: String,
    #[serde(default)]
    db: Value,
}

impl Record {
    pub(super) fn read(report: &Path, image: String, only_fixed: bool) -> Result<Self> {
        let file = File::open(report).context("the scanner wrote no report")?;
        let report: Report =
            serde_json::from_reader(BufReader::new(file)).context("reading the scan report")?;
        let mut findings = BTreeMap::new();
        for found in &report.matches {
            let severity = found.vulnerability.severity.to_ascii_lowercase();
            let known = super::SEVERITIES.contains(&severity.as_str());
            let name = if known { severity } else { "unknown".into() };
            *findings.entry(name).or_insert(0) += 1;
        }
        let fixed = |found: &&Match| found.vulnerability.fix.state == "fixed";
        // Grype versions differ in where they put this.
        let database = [&report.descriptor.db["status"], &report.descriptor.db]
            .iter()
            .find_map(|db| db["built"].as_str().map(str::to_owned));
        Ok(Self {
            time: timestamp(Some(SystemTime::now())),
            image,
            scanner: report.descriptor.version,
            database,
            only_fixed,
            fixable: report.matches.iter().filter(fixed).count() as u64,
            findings,
        })
    }

    fn count(&self, severity: &str) -> u64 {
        self.findings.get(severity).copied().unwrap_or(0)
    }
}

/// NAME and NAME:latest are the same image.
fn path(store: &Path, name: &str) -> Result<PathBuf> {
    let name = canonical(name)?;
    let tagged = alternate(&name).filter(|other| other.len() > name.len());
    entry(store, DIRECTORY, tagged.as_deref().unwrap_or(&name))
}

/// The records of one image, oldest first.
fn read(path: &Path) -> Result<Vec<Record>> {
    match fs::read(path) {
        Ok(text) => serde_json::from_slice(&text)
            .with_context(|| format!("reading the scan history {}", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

pub(super) fn add(store: &Path, name: &str, record: Record) -> Result<()> {
    let directory = store.join(DIRECTORY);
    match fs::DirBuilder::new().mode(0o700).create(&directory) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e.into()),
        _ => {}
    }
    // Two scans can end at the same time. Closing the directory unlocks it.
    let lock = File::open(&directory)?;
    // SAFETY: the descriptor stays open until the end of this function.
    let locked = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) };
    ensure!(locked == 0, io::Error::last_os_error());
    let path = path(store, name)?;
    let mut records = read(&path)?;
    records.push(record);
    let old = records.len().saturating_sub(KEPT);
    // No image name starts with a dot, and the lock allows one writer.
    let stage = directory.join(".new");
    let mut file = File::options()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&stage)?;
    serde_json::to_writer(&mut file, &records[old..])?;
    file.flush()?;
    fs::rename(&stage, &path)?;
    Ok(())
}

/// Print the records of an image, newest first.
pub(super) fn show(store: &Path, name: &str, json: bool) -> Result<()> {
    let mut records = read(&path(store, name)?)?;
    records.reverse();
    let mut out = io::stdout().lock();
    if json {
        serde_json::to_writer_pretty(&mut out, &records)?;
        writeln!(out)?;
        return Ok(());
    }
    if records.is_empty() {
        bail!("{name} has no recorded scan. Scan it with bolt scan {name}");
    }
    out.write_all(table(&records).as_bytes())?;
    Ok(())
}

fn table(records: &[Record]) -> String {
    let mut text = format!(
        "{:20}  {:12}  {:>8}  {:>6}  {:>6}  {:>6}  {:>6}  {:>7}\n",
        "TIME", "IMAGE ID", "CRITICAL", "HIGH", "MEDIUM", "LOW", "OTHER", "FIXABLE"
    );
    for record in records {
        let time = record.time.get(..19).unwrap_or(&record.time);
        let id = record.image.trim_start_matches("sha256:");
        let id = id.get(..12).unwrap_or(id);
        let shown = ["critical", "high", "medium", "low"].map(|name| record.count(name));
        let other = record.findings.values().sum::<u64>() - shown.iter().sum::<u64>();
        let [critical, high, medium, low] = shown;
        let note = if record.only_fixed {
            "  only fixed"
        } else {
            ""
        };
        text.push_str(&format!(
            "{:20}  {id:12}  {critical:>8}  {high:>6}  {medium:>6}  {low:>6}  {other:>6}  {:>7}{note}\n",
            format!("{time}Z"),
            record.fixable
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPORT: &str = r#"{"matches": [
        {"vulnerability": {"id": "A", "severity": "High", "fix": {"state": "fixed"}}},
        {"vulnerability": {"id": "B", "severity": "High", "fix": {"state": "not-fixed"}}},
        {"vulnerability": {"id": "C", "severity": "Strange"}}],
        "source": {"target": {"layers": [1, 2]}},
        "descriptor": {"name": "grype", "version": "0.99.1", "db": DB}}"#;

    struct Store(PathBuf);

    impl Store {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("bolt-{name}-{}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn record(&self, db: &str) -> Record {
            let report = self.0.join("report.json");
            fs::write(&report, REPORT.replace("DB", db)).unwrap();
            Record::read(&report, "sha256:0123456789abcdef".into(), false).unwrap()
        }
    }

    impl Drop for Store {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_report_becomes_counts() {
        let store = Store::new("scan-counts");
        let record = store.record(r#"{"status": {"built": "2026-12-01T00:00:00Z"}}"#);
        assert_eq!((record.count("high"), record.count("unknown")), (2, 1));
        assert_eq!((record.fixable, record.scanner.as_str()), (1, "0.99.1"));
        assert_eq!(record.database.as_deref(), Some("2026-12-01T00:00:00Z"));
        let older = store.record(r#"{"built": "2025-01-01T00:00:00Z"}"#);
        assert_eq!(older.database.as_deref(), Some("2025-01-01T00:00:00Z"));
        assert_eq!(store.record("null").database, None);

        let text = table(&[record]);
        let row: Vec<_> = text.lines().nth(1).unwrap().split_whitespace().collect();
        assert_eq!(row[1..], ["0123456789ab", "0", "2", "0", "0", "1", "1"]);

        let report = store.0.join("report.json");
        fs::write(&report, "{}").unwrap();
        assert!(Record::read(&report, String::new(), false).is_err());
    }

    #[test]
    fn only_the_newest_records_of_each_image_are_kept() {
        let store = Store::new("scan-kept");
        let mut record = store.record("null");
        for number in 0..KEPT as u64 + 3 {
            record.fixable = number;
            add(&store.0, "team/web", record.clone()).unwrap();
        }
        let kept = read(&path(&store.0, "docker.io/team/web:latest").unwrap()).unwrap();
        assert_eq!(kept.len(), KEPT);
        assert_eq!((kept[0].fixable, kept[KEPT - 1].fixable), (3, 52));
        assert!(read(&path(&store.0, "team/web:2").unwrap())
            .unwrap()
            .is_empty());
        assert!(show(&store.0, "team/web:2", false).is_err());

        fs::write(path(&store.0, "team/web").unwrap(), "damaged").unwrap();
        assert!(add(&store.0, "team/web", record).is_err());
    }
}
