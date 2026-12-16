//! The only build graph that Bolt reads: a build context from an address.
//! Buildx sends it to look for policy files before it starts the build.
use super::wire::{entry, fields};
use crate::build::remote::Source;
use anyhow::{bail, ensure, Context, Result};
use std::collections::BTreeMap;

const GRAPHS: &str = "Bolt's build engine does not run build graphs";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Graph {
    pub source: Source,
    pub keep_git: bool,
}

/// What one step of the graph does.
enum Step {
    Source(String, BTreeMap<String, String>),
    /// Unpacks the downloaded file.
    Unpack,
    /// Only names the last step.
    Result,
}

impl Graph {
    pub fn parse(definition: &[u8]) -> Result<Self> {
        let mut steps = Vec::new();
        fields(definition, |number, value| {
            if number == 1 {
                steps.push(step(value.bytes()?)?);
            }
            Ok(())
        })?;
        let mut source = None;
        let mut unpacks = 0;
        for step in steps {
            match step {
                Step::Source(address, options) => {
                    ensure!(source.is_none(), GRAPHS);
                    source = Some((address, options));
                }
                Step::Unpack => unpacks += 1,
                Step::Result => {}
            }
        }
        let (address, options) = source.context(GRAPHS)?;
        let graph = match address.strip_prefix("git://") {
            Some(short) => repository(short, &options)?,
            None => file(&address, &options)?,
        };
        let wanted = usize::from(matches!(graph.source, Source::File(_)));
        ensure!(unpacks == wanted, GRAPHS);
        Ok(graph)
    }
}

fn step(input: &[u8]) -> Result<Step> {
    let mut step = Step::Result;
    fields(input, |number, value| {
        match number {
            3 => {
                let (mut address, mut options) = (String::new(), BTreeMap::new());
                fields(value.bytes()?, |number, value| {
                    match number {
                        1 => address = value.text()?,
                        2 => entry(value.bytes()?, &mut options)?,
                        _ => bail!(GRAPHS),
                    }
                    Ok(())
                })?;
                step = Step::Source(address, options);
            }
            4 => {
                let mut actions = 0;
                fields(value.bytes()?, |_, value| {
                    actions += 1;
                    fields(value.bytes()?, |number, value| match number {
                        1..=3 => Ok(()),
                        4 => unpack(value.bytes()?),
                        _ => bail!(GRAPHS),
                    })
                })?;
                ensure!(actions == 1, GRAPHS);
                step = Step::Unpack;
            }
            // Inputs, the platform and its constraints.
            1 | 10 | 11 => {}
            _ => bail!(GRAPHS),
        }
        Ok(())
    })?;
    Ok(step)
}

/// Only the copy that unpacks the whole context.
fn unpack(input: &[u8]) -> Result<()> {
    let (mut target, mut unpacks) = (String::new(), false);
    fields(input, |number, value| {
        match number {
            2 => target = value.text()?,
            7 => unpacks = value.number()? != 0,
            // Filters would hide files from the caller.
            12 | 13 | 16 => bail!(GRAPHS),
            _ => {}
        }
        Ok(())
    })?;
    ensure!(unpacks && target == "/", GRAPHS);
    Ok(())
}

fn file(address: &str, options: &BTreeMap<String, String>) -> Result<Graph> {
    for option in options.keys() {
        ensure!(option == "http.filename", "unsupported option {option}");
    }
    let source = Source::parse(address).filter(|source| matches!(source, Source::File(_)));
    Ok(Graph {
        source: source.context(GRAPHS)?,
        keep_git: false,
    })
}

fn repository(short: &str, options: &BTreeMap<String, String>) -> Result<Graph> {
    let mut keep_git = false;
    for (option, value) in options {
        match option.as_str() {
            "git.keepgitdir" => keep_git = value == "true",
            // Names of secrets that this client could have, and a hint.
            "git.fullurl" | "git.authtokensecret" | "git.authheadersecret" | "git.advice" => {}
            // Such an address gets its own error.
            "git.knownsshhosts" | "git.mountsshsock" => {}
            _ => bail!("unsupported option {option}"),
        }
    }
    let url = options.get("git.fullurl").context(GRAPHS)?;
    let address = match short.split_once('#') {
        Some((_, fragment)) => format!("{url}#{fragment}"),
        None => url.clone(),
    };
    Ok(Graph {
        source: Source::Repository(address),
        keep_git,
    })
}

#[cfg(test)]
mod tests {
    use super::super::wire::Message;
    use super::*;

    fn source(address: &str, options: &[(&str, &str)]) -> Message {
        let source = options.iter().fold(
            Message::default().bytes(1, address.as_bytes()),
            |message, (name, value)| message.entry(2, name, value.as_bytes()),
        );
        Message::default().message(3, &source)
    }

    fn copy(unpacks: u64) -> Message {
        let copy = Message::default()
            .bytes(1, b"/context")
            .bytes(2, b"/")
            .number(7, unpacks);
        let action = Message::default().number(2, 1).message(4, &copy);
        let actions = Message::default().message(2, &action);
        Message::default().message(4, &actions)
    }

    fn parse(steps: &[Message]) -> Result<Graph> {
        let last = Message::default().message(1, &Message::default().bytes(1, b"sha256:0"));
        let graph = steps
            .iter()
            .chain([&last])
            .fold(Message::default(), |graph, step| graph.message(1, step));
        Graph::parse(&graph.framed()[5..])
    }

    #[test]
    fn contexts_are_read_and_other_graphs_are_refused() {
        let archive = source("https://h/c.tar", &[("http.filename", "context")]);
        let found = parse(&[archive.clone(), copy(1)]).unwrap();
        assert_eq!(found.source, Source::File("https://h/c.tar".into()));
        let url = ("git.fullurl", "https://h/r.git");
        let found = parse(&[source("git://h/r.git#v1:d", &[url])]).unwrap();
        let address = "https://h/r.git#v1:d".to_owned();
        assert_eq!(found.source, Source::Repository(address));
        assert!(!found.keep_git);

        let run = Message::default().message(2, &Message::default().number(2, 1));
        for steps in [
            vec![],
            vec![archive.clone()],
            vec![archive.clone(), copy(0)],
            vec![archive.clone(), archive.clone(), copy(1)],
            vec![archive, copy(1), run],
            vec![source("docker-image://docker.io/library/a:1", &[])],
            vec![source("local://context", &[]), copy(1)],
            vec![source("git://h/r.git", &[url, ("git.checksum", "1")])],
        ] {
            assert!(parse(&steps).is_err());
        }
    }
}
