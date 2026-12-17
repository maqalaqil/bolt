//! A daemon-local Docker event journal. Store compact records once and encode
//! JSON only for a reader. An idle or disconnected client never holds up a job.
use super::{
    filters::{decode_query_value, values},
    labels, query_args, Pending, Reply,
};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    io::{self, Write},
    rc::Rc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const CAPACITY: usize = 256;

#[derive(Clone, Debug)]
enum Actor {
    Container {
        id: String,
        name: String,
        image: String,
        labels: labels::Labels,
    },
    Volume(String),
}

#[derive(Clone, Debug)]
enum Detail {
    None,
    Exit(i32),
    Signal(i32),
    PreviousName(String),
}

#[derive(Clone, Debug)]
struct Event {
    at: Duration,
    actor: Rc<Actor>,
    action: &'static str,
    detail: Detail,
}

impl Event {
    fn attributes(&self) -> BTreeMap<String, String> {
        let mut attrs = match self.actor.as_ref() {
            Actor::Container {
                name,
                image,
                labels,
                ..
            } => {
                // Keep the full user map in inspect and ps, but never let
                // metadata forge a lifecycle event or its exit status.
                let mut attrs = labels.map().clone();
                for key in ["oldName", "signal", "exitCode"] {
                    attrs.remove(key);
                }
                attrs.insert("name".into(), name.clone());
                attrs.insert("image".into(), image.clone());
                attrs
            }
            Actor::Volume(_) => BTreeMap::from([("driver".into(), "local".into())]),
        };
        match &self.detail {
            Detail::None => None,
            Detail::Exit(code) => attrs.insert("exitCode".into(), code.to_string()),
            Detail::Signal(sig) => attrs.insert("signal".into(), sig.to_string()),
            Detail::PreviousName(old) => attrs.insert("oldName".into(), format!("/{old}")),
        };
        attrs
    }

    fn encode(&self) -> Vec<u8> {
        let (kind, id) = match self.actor.as_ref() {
            Actor::Container { id, .. } => ("container", id),
            Actor::Volume(name) => ("volume", name),
        };
        let mut msg = json!({
            "Type":kind, "Action":self.action, "Actor":{"ID":id,"Attributes":self.attributes()},
            "scope":"local", "time":self.at.as_secs(), "timeNano":self.at.as_nanos()
        });
        // Older API clients still look for the original container fields.
        if let Actor::Container { image, .. } = self.actor.as_ref() {
            msg["status"] = Value::from(self.action);
            msg["id"] = Value::from(id.as_str());
            msg["from"] = Value::from(image.as_str());
        }
        let mut bytes = msg.to_string().into_bytes();
        bytes.push(b'\n');
        bytes
    }
}

#[derive(Debug, Default)]
struct History {
    next: u64,
    entries: VecDeque<Event>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Journal(Rc<RefCell<History>>);

pub(super) struct Publisher {
    journal: Journal,
    actor: Rc<Actor>,
}

impl Journal {
    fn append(&self, actor: Rc<Actor>, action: &'static str, detail: Detail, at: SystemTime) {
        let mut history = self.0.borrow_mut();
        if history.entries.len() == CAPACITY {
            history.entries.pop_front();
        }
        history.entries.push_back(Event {
            actor,
            action,
            detail,
            at: at.duration_since(UNIX_EPOCH).unwrap_or_default(),
        });
        history.next += 1;
    }

    pub(super) fn container(
        &self,
        id: &str,
        name: Option<&str>,
        image: &str,
        labels: labels::Labels,
        created: SystemTime,
    ) -> Publisher {
        let actor = Rc::new(Actor::Container {
            id: id.into(),
            name: name.map_or_else(|| format!("bolt-{}", &id[..12]), str::to_owned),
            image: image.into(),
            labels,
        });
        self.append(actor.clone(), "create", Detail::None, created);
        Publisher {
            journal: self.clone(),
            actor,
        }
    }

    pub(super) fn volume(&self, name: &str, action: &'static str) {
        self.append(
            Rc::new(Actor::Volume(name.to_owned())),
            action,
            Detail::None,
            SystemTime::now(),
        );
    }

    pub(super) fn subscribe(&self, query: &str) -> Result<Reply> {
        let mut args = query_args(query)?;
        let since = args.remove("since").map(timestamp).transpose()?;
        let until = args.remove("until").map(timestamp).transpose()?;
        if let (Some(a), Some(b)) = (since, until) {
            ensure!(a <= b, "since cannot be later than until");
        }
        let filters = if let Some(encoded) = args.remove("filters") {
            let raw = decode_query_value(encoded)?;
            ensure!(raw.trim_start().starts_with('{'), "expected filters object");
            let f = serde_json::from_str::<Filters>(&raw)?;
            ensure!(
                [
                    &f.kind,
                    &f.event,
                    &f.scope,
                    &f.container,
                    &f.image,
                    &f.volume
                ]
                .into_iter()
                .flatten()
                .all(|s| !s.is_empty() && s.len() <= 128),
                "event filter values must be 1 to 128 bytes"
            );
            f
        } else {
            Filters::default()
        };
        ensure!(args.is_empty(), "unsupported events option");
        // Snapshot replay and set the cursor in the same turn. A full history
        // must not drop the first replayed event as new jobs arrive.
        let history = self.0.borrow();
        let mut stream = Stream {
            journal: self.clone(),
            since,
            until,
            filters,
            cursor: history.next,
            replay: VecDeque::new(),
        };
        if since.is_some() || until.is_some() {
            stream.replay = history
                .entries
                .iter()
                .filter(|e| stream.accepts(e))
                .cloned()
                .collect();
        }
        Ok(Reply::Wait(Pending::Events(Box::new(stream))))
    }
}

impl Publisher {
    pub(super) fn record(&self, action: &'static str, at: SystemTime) {
        self.journal
            .append(self.actor.clone(), action, Detail::None, at);
    }

    pub(super) fn exit(&self, code: i32, at: SystemTime) {
        self.journal
            .append(self.actor.clone(), "die", Detail::Exit(code), at);
    }

    pub(super) fn signal(&self, signal: i32) {
        self.journal.append(
            self.actor.clone(),
            "kill",
            Detail::Signal(signal),
            SystemTime::now(),
        );
    }

    pub(super) fn rename(&mut self, new: &str) {
        // Earlier records keep the old name even after renaming or removal.
        if let Actor::Container { name, .. } = Rc::make_mut(&mut self.actor) {
            let old = std::mem::replace(name, new.into());
            self.journal.append(
                self.actor.clone(),
                "rename",
                Detail::PreviousName(old),
                SystemTime::now(),
            );
        }
    }
}

// Docker clients normalize calendar dates and relative durations to Unix
// seconds. Avoid floating-point rounding when resuming a nanosecond cursor.
pub(super) fn timestamp(encoded: &str) -> Result<Duration> {
    let text = decode_query_value(encoded)?;
    let (seconds, nanos) = match text.split_once('.') {
        Some((s, fraction)) => {
            ensure!(
                (1..=9).contains(&fraction.len()) && fraction.bytes().all(|b| b.is_ascii_digit()),
                "invalid fractional timestamp"
            );
            (
                s,
                fraction.parse::<u32>()? * 10u32.pow(9 - fraction.len() as u32),
            )
        }
        None => (text.as_str(), 0),
    };
    ensure!(
        seconds.bytes().all(|b| b.is_ascii_digit()),
        "expected Unix timestamp"
    );
    let at = Duration::new(seconds.parse().context("expected Unix timestamp")?, nanos);
    ensure!(at.as_nanos() <= i64::MAX as u128, "timestamp out of range");
    Ok(at)
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Filters {
    label: labels::Filter,
    #[serde(rename = "type", deserialize_with = "values")]
    kind: Vec<String>,
    #[serde(deserialize_with = "values")]
    event: Vec<String>,
    #[serde(deserialize_with = "values")]
    scope: Vec<String>,
    #[serde(deserialize_with = "values")]
    container: Vec<String>,
    #[serde(deserialize_with = "values")]
    image: Vec<String>,
    #[serde(deserialize_with = "values")]
    volume: Vec<String>,
}

impl Filters {
    fn matches(&self, entry: &Event) -> bool {
        let exact = |set: &[String], value: &str| set.is_empty() || set.iter().any(|s| s == value);
        // `health_status` also selects `health_status: healthy`.
        let name = entry.action.split(": ").next().unwrap_or_default();
        if !(exact(&self.event, entry.action) || exact(&self.event, name))
            || !exact(&self.scope, "local")
        {
            return false;
        }
        let actor_matches = match entry.actor.as_ref() {
            Actor::Container {
                id, name, image, ..
            } => {
                exact(&self.kind, "container")
                    && self.volume.is_empty()
                    && exact(&self.image, image)
                    && (self.container.is_empty()
                        || self
                            .container
                            .iter()
                            .any(|s| id.starts_with(s) || name.starts_with(s)))
            }
            Actor::Volume(name) => {
                exact(&self.kind, "volume")
                    && self.container.is_empty()
                    && self.image.is_empty()
                    && (self.volume.is_empty() || self.volume.iter().any(|s| name.starts_with(s)))
            }
        };
        // Docker event label filters operate on the final actor attributes,
        // including the name and image as they were when the event occurred.
        actor_matches && (self.label.is_empty() || self.label.matches(&entry.attributes()))
    }
}

#[derive(Debug)]
pub(super) struct Stream {
    journal: Journal,
    since: Option<Duration>,
    until: Option<Duration>,
    filters: Filters,
    cursor: u64,
    replay: VecDeque<Event>,
}

fn now() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

impl Stream {
    fn accepts(&self, e: &Event) -> bool {
        self.since.is_none_or(|t| e.at >= t)
            && self.until.is_none_or(|t| e.at <= t)
            && self.filters.matches(e)
    }

    pub(super) fn wake(&self, timeout: &mut i32) {
        if !self.replay.is_empty() || self.cursor < self.journal.0.borrow().next {
            *timeout = 0;
        } else if let Some(t) = self.until {
            let ms = t.saturating_sub(now()).as_nanos().div_ceil(1_000_000);
            *timeout = (*timeout).min(ms.min(i32::MAX as u128) as i32);
        }
    }

    pub(super) fn advance(&mut self, out: &mut Vec<u8>) -> io::Result<bool> {
        // Each connection owns at most one finite batch of encoded events.
        // A slow reader that outlives the journal gets an incomplete HTTP
        // response instead of a clean EOF that would hide lost events.
        let history = self.journal.0.borrow();
        let first = history.next - history.entries.len() as u64;
        if self.cursor < first {
            return Err(io::Error::other("event subscriber fell behind"));
        }
        while out.len() < 16 * 1024 {
            let data = if let Some(entry) = self.replay.pop_front() {
                entry.encode()
            } else if self.cursor < history.next {
                let entry = &history.entries[(self.cursor - first) as usize];
                self.cursor += 1;
                if !self.accepts(entry) {
                    continue;
                }
                entry.encode()
            } else {
                if self.until.is_some_and(|t| now() >= t) {
                    out.extend_from_slice(b"0\r\n\r\n");
                    return Ok(false);
                }
                break;
            };
            write!(out, "{:x}\r\n", data.len())?;
            out.extend_from_slice(&data);
            out.extend_from_slice(b"\r\n");
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listen(journal: &Journal, query: &str) -> Result<Box<Stream>> {
        let Reply::Wait(Pending::Events(stream)) = journal.subscribe(query)? else {
            panic!()
        };
        Ok(stream)
    }

    #[test]
    fn snapshot_and_slow_reader_are_bounded_independently() -> Result<()> {
        let journal = Journal::default();
        let mut lagging = listen(&journal, "")?;
        for i in 0..=CAPACITY {
            journal.volume(&format!("cache-{i}"), "create");
        }
        assert!(lagging.advance(&mut Vec::new()).is_err());
        let mut replay = listen(&journal, "since=0")?;
        assert_eq!(replay.replay.len(), CAPACITY);
        assert_eq!(journal.0.borrow().entries.len(), CAPACITY);
        assert_eq!(
            serde_json::from_slice::<Value>(&replay.replay[0].encode())?["Actor"]["ID"],
            "cache-1"
        );
        journal.volume("cache-2", "destroy");
        // No writes until the caller has sent HTTP headers. Arrival of one
        // more record must not age out the beginning of a full snapshot.
        let mut output = Vec::new();
        assert!(replay.advance(&mut output)?);
        assert!(!output.is_empty() && output.len() < 18 * 1024);
        let mut latest = listen(
            &journal,
            r#"since=0&filters={"volume":["cache-2"],"event":{"destroy":true}}"#,
        )?;
        assert_eq!(latest.replay.len(), 1);
        assert!(latest.advance(&mut Vec::new())?);
        assert!(latest.replay.is_empty());
        Ok(())
    }

    #[test]
    fn nanosecond_ranges_are_inclusive_and_exact() -> Result<()> {
        let db = Journal::default();
        let at = UNIX_EPOCH + Duration::new(1_790_000_000, 1);
        let job = db.container(
            "1234567890abcdef",
            None,
            "demo",
            labels::Labels::default(),
            at,
        );
        job.record("start", at + Duration::from_nanos(1));
        let replay = listen(
            &db,
            "since=1790000000.000000001&until=1790000000%2E000000001",
        )?;
        assert_eq!(replay.replay.len(), 1);
        assert_eq!(replay.replay[0].action, "create");
        let mut bytes = Vec::new();
        let mut past = listen(&db, "until=1")?;
        assert!(!past.advance(&mut bytes)?);
        assert_eq!(bytes, b"0\r\n\r\n");
        assert_eq!(timestamp("12.01")?, Duration::new(12, 10_000_000));
        Ok(())
    }

    #[test]
    fn event_filters_see_historical_attributes_and_cannot_spoof_lifecycle_fields() -> Result<()> {
        let db = Journal::default();
        let body = json!({"Labels":{
            "project":"lab","name":"fake","image":"spoof","oldName":"fake",
            "exitCode":"0","signal":"1"
        }});
        let labels = labels::Labels::parse(&serde_json::to_vec(&body)?, &body)?;
        let mut job = db.container("id", Some("before"), "demo", labels.clone(), UNIX_EPOCH);
        job.rename("after");
        job.signal(9);
        job.exit(137, SystemTime::now());
        drop(job);
        db.volume("cache", "create");
        let replay = listen(
            &db,
            r#"since=0&filters={"label":["project=lab","image=demo"]}"#,
        )?;
        assert_eq!(replay.replay.len(), 4);
        let attrs = |index: usize| replay.replay[index].attributes();
        assert_eq!(attrs(0)["name"], "before");
        assert!(!attrs(0).contains_key("oldName"));
        assert!(!attrs(0).contains_key("exitCode"));
        assert!(!attrs(0).contains_key("signal"));
        assert_eq!(attrs(1)["oldName"], "/before");
        assert_eq!(attrs(1)["name"], "after");
        assert_eq!(attrs(2)["signal"], "9");
        assert_eq!(attrs(3)["exitCode"], "137");
        assert_eq!(labels.map()["name"], "fake");
        assert_eq!(labels.map()["exitCode"], "0");
        for (filter, action) in [
            ("name=before", "create"),
            ("exitCode=137", "die"),
            ("driver=local", "create"),
        ] {
            let query = format!("since=0&filters={}", json!({"label":[filter]}));
            let replay = listen(&db, &query)?;
            assert_eq!(replay.replay.len(), 1);
            assert_eq!(replay.replay[0].action, action);
        }
        Ok(())
    }
}
