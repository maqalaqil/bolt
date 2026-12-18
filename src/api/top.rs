//! List a container's processes like ps, without running it on the host.
use super::{error, filters::decode_query_value, query_args, Container, Http, Reply};
use crate::limits::{tree, Stat};
use anyhow::{bail, ensure, Context, Result};
use serde_json::json;
use std::{
    fs,
    io::Read,
    time::{SystemTime, UNIX_EPOCH},
};

/// Bytes of a command line that a row shows, as much as Linux returned for
/// /proc/PID/cmdline before 4.2. The rest is cut off.
const COMMAND_LINE: u64 = 4096;

#[derive(Debug, Copy, Clone, PartialEq)]
enum Column {
    User,
    Pid,
    Parent,
    Group,
    Load,
    Memory,
    Virtual,
    Resident,
    State,
    Started,
    Elapsed,
    Terminal,
    Time,
    Name,
    Command,
}

use Column::*;

const FULL: [(&str, Column); 8] = [
    ("UID", User),
    ("PID", Pid),
    ("PPID", Parent),
    ("C", Load),
    ("STIME", Started),
    ("TTY", Terminal),
    ("TIME", Time),
    ("CMD", Command),
];
const USER: [(&str, Column); 11] = [
    ("USER", User),
    ("PID", Pid),
    ("%CPU", Load),
    ("%MEM", Memory),
    ("VSZ", Virtual),
    ("RSS", Resident),
    ("TTY", Terminal),
    ("STAT", State),
    ("START", Started),
    ("TIME", Time),
    ("COMMAND", Command),
];

fn named(name: &str) -> Result<(&'static str, Column)> {
    Ok(match name {
        "user" | "euser" | "uname" => ("USER", User),
        "uid" | "euid" => ("UID", User),
        "pid" => ("PID", Pid),
        "ppid" => ("PPID", Parent),
        "gid" | "egid" => ("GID", Group),
        "c" => ("C", Load),
        "pcpu" | "%cpu" => ("%CPU", Load),
        "pmem" | "%mem" => ("%MEM", Memory),
        "vsz" | "vsize" => ("VSZ", Virtual),
        "rss" | "rssize" | "rsz" => ("RSS", Resident),
        "stat" | "state" | "s" => ("STAT", State),
        "stime" | "start" | "start_time" => ("STIME", Started),
        "etimes" => ("ELAPSED", Elapsed),
        "tty" | "tt" | "tname" => ("TTY", Terminal),
        "time" | "cputime" => ("TIME", Time),
        "comm" | "ucmd" | "ucomm" => ("COMMAND", Name),
        "cmd" => ("CMD", Command),
        "args" | "command" => ("COMMAND", Command),
        _ => bail!("unsupported ps column {name:?}"),
    })
}

fn columns(args: &str) -> Result<Vec<(String, Column)>> {
    let titled = |list: &[(&str, Column)]| {
        list.iter()
            .map(|(title, column)| ((*title).to_owned(), *column))
            .collect()
    };
    let mut words = args.split_ascii_whitespace();
    let mut chosen = Vec::new();
    let mut preset: Option<&[(&str, Column)]> = None;
    while let Some(word) = words.next() {
        let list = match word {
            "-ef" | "-e" | "-f" | "ef" => {
                preset = Some(&FULL);
                continue;
            }
            "aux" | "-aux" | "au" | "u" => {
                preset = Some(&USER);
                continue;
            }
            "-A" | "-a" | "a" | "x" | "ax" => continue,
            "-o" | "o" | "-eo" | "axo" => words.next().context("expected ps columns")?,
            _ => match word.strip_prefix("-eo").or_else(|| word.strip_prefix("-o")) {
                Some(list) => list,
                None => bail!("unsupported ps option {word:?}, use -ef, aux or -o COLUMNS"),
            },
        };
        for item in list.split(',').filter(|item| !item.is_empty()) {
            let (name, title) = item.split_once('=').unwrap_or((item, ""));
            let (default, column) = named(name)?;
            let title = if title.is_empty() { default } else { title };
            chosen.push((title.to_owned(), column));
        }
    }
    if chosen.is_empty() {
        return Ok(titled(preset.unwrap_or(&FULL)));
    }
    ensure!(chosen.len() <= 32, "too many ps columns");
    Ok(chosen)
}

/// What ps would show for one process.
struct Process {
    pid: libc::pid_t,
    stat: Stat,
    ids: [String; 2],
    resident: u64,
    name: String,
    command: String,
}

impl Process {
    /// None for a process that exited in the meantime.
    fn read(pid: libc::pid_t, users: &[IdRange], groups: &[IdRange]) -> Option<Self> {
        let stat = Stat::read(pid)?;
        let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        let field = |name: &str| status.lines().find_map(|l| l.strip_prefix(name));
        // Real, effective, saved and filesystem ID.
        let id = |name: &str| {
            field(name)?
                .split_ascii_whitespace()
                .nth(1)?
                .parse::<u32>()
                .ok()
        };
        let name = field("Name:")?.trim().to_owned();
        let raw = command_line(pid);
        let words: Vec<_> = raw
            .split(|b| *b == 0)
            .map(String::from_utf8_lossy)
            .collect();
        let command = words.join(" ").trim_end().to_owned();
        Some(Self {
            pid,
            ids: [
                match inner(users, id("Uid:")?) {
                    0 => "root".into(),
                    user => user.to_string(),
                },
                inner(groups, id("Gid:")?).to_string(),
            ],
            resident: field("VmRSS:")
                .and_then(|v| v.trim().strip_suffix(" kB")?.parse().ok())
                .unwrap_or(0),
            // Kernel threads and zombies have no command line.
            command: if command.is_empty() {
                format!("[{name}]")
            } else {
                command
            },
            stat,
            name,
        })
    }

    fn show(&self, column: Column, host: &Host) -> String {
        let used = (self.stat.user + self.stat.system) / host.ticks;
        let age = host.uptime.saturating_sub(self.stat.started / host.ticks);
        match column {
            User => self.ids[0].clone(),
            Group => self.ids[1].clone(),
            Pid => self.pid.to_string(),
            Parent => self.stat.parent.to_string(),
            Load => (used * 100 / age.max(1)).to_string(),
            Memory => {
                let percent = self.resident as f64 * 100.0 / host.memory.max(1) as f64;
                format!("{percent:.1}")
            }
            Virtual => (self.stat.virtual_bytes / 1024).to_string(),
            Resident => self.resident.to_string(),
            State => self.stat.state.to_string(),
            Started => started(host.now.saturating_sub(age), host.now),
            Elapsed => age.to_string(),
            Terminal => terminal(self.stat.terminal),
            Time => format!("{:02}:{:02}:{:02}", used / 3600, used / 60 % 60, used % 60),
            Name => self.name.clone(),
            Command => self.command.clone(),
        }
    }
}

struct Host {
    ticks: u64,
    uptime: u64,
    memory: u64,
    now: u64,
}

impl Host {
    fn read() -> Result<Self> {
        let sysconf = |name| {
            // SAFETY: sysconf takes a constant and has no memory effects.
            u64::try_from(unsafe { libc::sysconf(name) })
                .unwrap_or(1)
                .max(1)
        };
        let uptime = fs::read_to_string("/proc/uptime")?;
        let uptime = uptime.split('.').next().unwrap_or_default().parse()?;
        Ok(Self {
            ticks: sysconf(libc::_SC_CLK_TCK),
            uptime,
            memory: sysconf(libc::_SC_PHYS_PAGES) * sysconf(libc::_SC_PAGESIZE) / 1024,
            now: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        })
    }
}

/// The time of day for a recent start, otherwise the date.
fn started(at: u64, now: u64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let time = at as _;
    let mut tm = std::mem::MaybeUninit::uninit();
    // SAFETY: localtime_r receives valid storage and initializes it on success.
    let tm: libc::tm = unsafe {
        if libc::localtime_r(&time, tm.as_mut_ptr()).is_null() {
            return "?".into();
        }
        tm.assume_init()
    };
    if now.saturating_sub(at) < 24 * 3600 {
        format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
    } else {
        format!("{}{:02}", MONTHS[tm.tm_mon as usize % 12], tm.tm_mday)
    }
}

fn terminal(device: i32) -> String {
    let major = (device >> 8) & 0xfff;
    let minor = (device & 0xff) | ((device >> 12) & 0xfff00);
    match major {
        0 => "?".into(),
        4 => format!("tty{minor}"),
        136..=143 => format!("pts/{}", (major - 136) * 256 + minor),
        _ => format!("{major}:{minor}"),
    }
}

/// One line of uid_map: the first ID inside, the first outside, and a count.
type IdRange = [u32; 3];

/// The start of a command line. Containers choose its length.
fn command_line(pid: libc::pid_t) -> Vec<u8> {
    let mut raw = Vec::new();
    if let Ok(file) = fs::File::open(format!("/proc/{pid}/cmdline")) {
        let _ = file.take(COMMAND_LINE).read_to_end(&mut raw);
    }
    raw
}

fn mapping(pid: libc::pid_t, file: &str) -> Vec<IdRange> {
    fs::read_to_string(format!("/proc/{pid}/{file}"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_ascii_whitespace().map(|n| n.parse().ok());
            Some([fields.next()??, fields.next()??, fields.next()??])
        })
        .collect()
}

/// The ID that the container's own users see.
fn inner(map: &[IdRange], id: u32) -> u32 {
    map.iter()
        .find_map(|[inside, outside, count]| {
            let offset = id.checked_sub(*outside).filter(|offset| offset < count)?;
            inside.checked_add(offset)
        })
        .unwrap_or(id)
}

impl Container {
    pub(super) fn top(&self, query: &str, commands: &[libc::pid_t]) -> Result<Reply> {
        let mut args = query_args(query)?;
        let wanted = args.remove("ps_args").unwrap_or_default();
        ensure!(args.is_empty(), "unsupported top query");
        let columns = columns(&decode_query_value(wanted)?)?;
        let Some(child) = self.child.as_ref().filter(|_| self.running()) else {
            return Ok(error(409, "container is not running"));
        };
        let pids = match child.group() {
            Some(group) => group.members()?,
            None => {
                let mut roots = vec![child.pid()];
                roots.extend(commands);
                tree(&roots)?
            }
        };
        let host = Host::read()?;
        let users = mapping(child.pid(), "uid_map");
        let groups = mapping(child.pid(), "gid_map");
        let rows: Vec<Vec<String>> = pids
            .into_iter()
            .filter_map(|pid| Process::read(pid, &users, &groups))
            .map(|process| {
                columns
                    .iter()
                    .map(|(_, column)| process.show(*column, &host))
                    .collect()
            })
            .collect();
        let titles: Vec<_> = columns.iter().map(|(title, _)| title).collect();
        Ok(Http(200, json!({"Titles":titles, "Processes":rows})))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ps_arguments_select_columns() {
        let titles = |args: &str| -> Vec<String> {
            columns(args).unwrap().into_iter().map(|(t, _)| t).collect()
        };
        assert_eq!(titles("").join(" "), "UID PID PPID C STIME TTY TIME CMD");
        assert_eq!(titles("-ef"), titles(""));
        assert_eq!(titles("aux")[2], "%CPU");
        assert_eq!(titles("-o pid,comm"), ["PID", "COMMAND"]);
        assert_eq!(titles("-eo pid,args=WHAT"), ["PID", "WHAT"]);
        assert_eq!(titles("-opid -o ppid"), ["PID", "PPID"]);
        for args in ["-Z", "-o", "-o pid,secret", "--forest"] {
            assert!(columns(args).is_err(), "{args}");
        }
    }

    #[test]
    fn processes_show_container_ids() {
        let map = [[0, 1002, 1], [1, 231_072, 65536]];
        assert_eq!(inner(&map, 1002), 0);
        assert_eq!(inner(&map, 231_076), 5);
        assert_eq!(inner(&map, 4), 4);
        assert_eq!(terminal(0), "?");
        assert_eq!(terminal(136 << 8 | 3), "pts/3");
    }

    #[test]
    fn own_process_has_every_column() {
        let pid = std::process::id() as libc::pid_t;
        let process = Process::read(pid, &[], &[]).unwrap();
        let host = Host::read().unwrap();
        for (_, column) in FULL.iter().chain(&USER) {
            assert!(!process.show(*column, &host).is_empty(), "{column:?}");
        }
        assert_eq!(process.show(Pid, &host), pid.to_string());
    }

    #[test]
    fn long_command_lines_are_cut_off() {
        let long = "x".repeat(100_000);
        let mut child = std::process::Command::new("sh")
            .args(["-c", "sleep 30; :", "sh", &long])
            .spawn()
            .unwrap();
        let pid = child.id() as libc::pid_t;
        // Wait until the child runs sh, not the forked test.
        let mut command = String::new();
        for _ in 0..200 {
            command = Process::read(pid, &[], &[]).unwrap().command;
            if command.starts_with("sh ") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let _ = child.kill();
        let _ = child.wait();
        assert!(command.len() <= COMMAND_LINE as usize, "{}", command.len());
        assert!(command.starts_with("sh -c sleep 30; : sh xxx"), "{command}");
    }
}
