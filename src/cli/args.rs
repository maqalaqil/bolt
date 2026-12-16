//! Options in Docker's forms: `--name VALUE`, `--name=VALUE`, `-n VALUE`,
//! `-nVALUE` and grouped flags such as `-fv`. Unknown options are errors.
use anyhow::{bail, ensure, Result};

pub(crate) struct Opt {
    long: &'static str,
    short: Option<&'static str>,
    value: bool,
}

impl Opt {
    pub(crate) fn flag(long: &'static str, short: Option<&'static str>) -> Self {
        Self {
            long,
            short,
            value: false,
        }
    }

    pub(crate) fn value(long: &'static str, short: Option<&'static str>) -> Self {
        Self {
            long,
            short,
            value: true,
        }
    }
}

#[derive(Debug)]
pub(crate) struct Args {
    usage: &'static str,
    options: Vec<(&'static str, String)>,
    names: Vec<String>,
}

impl Args {
    pub(crate) fn parse(args: Vec<String>, usage: &'static str, known: &[Opt]) -> Result<Self> {
        Self::read(args, usage, known, false)
    }

    /// Options end at the first name. Everything after it belongs to the
    /// program that runs in the container.
    pub(crate) fn leading(args: Vec<String>, usage: &'static str, known: &[Opt]) -> Result<Self> {
        Self::read(args, usage, known, true)
    }

    fn read(args: Vec<String>, usage: &'static str, known: &[Opt], leading: bool) -> Result<Self> {
        let mut parsed = Self {
            usage,
            options: Vec::new(),
            names: Vec::new(),
        };
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            if arg == "--" {
                parsed.names.extend(args);
                break;
            }
            if arg == "--help" {
                bail!(usage);
            }
            if arg.starts_with("--") {
                let (name, inline) = match arg.split_once('=') {
                    Some((name, value)) => (name, Some(value.to_owned())),
                    None => (arg.as_str(), None),
                };
                let Some(opt) = known.iter().find(|opt| opt.long == name) else {
                    bail!("unsupported option {name}. {usage}");
                };
                let value = match (opt.value, inline) {
                    (true, Some(value)) => value,
                    (true, None) => match args.next() {
                        Some(value) => value,
                        None => bail!("expected a value for {name}. {usage}"),
                    },
                    (false, None) => String::new(),
                    (false, Some(_)) => bail!("{name} takes no value. {usage}"),
                };
                parsed.options.push((opt.long, value));
            } else if arg.len() > 1 && arg.starts_with('-') {
                parsed.short(&arg[1..], known, &mut args)?;
            } else {
                parsed.names.push(arg);
                if leading {
                    parsed.names.extend(args);
                    break;
                }
            }
        }
        Ok(parsed)
    }

    fn short(
        &mut self,
        group: &str,
        known: &[Opt],
        args: &mut impl Iterator<Item = String>,
    ) -> Result<()> {
        let usage = self.usage;
        for (at, letter) in group.char_indices() {
            let name = format!("-{letter}");
            let Some(opt) = known.iter().find(|opt| opt.short == Some(&name)) else {
                bail!("unsupported option {name}. {usage}");
            };
            if !opt.value {
                self.options.push((opt.long, String::new()));
                continue;
            }
            let rest = &group[at + letter.len_utf8()..];
            let value = if rest.is_empty() {
                args.next()
            } else {
                Some(rest.strip_prefix('=').unwrap_or(rest).to_owned())
            };
            let Some(value) = value else {
                bail!("expected a value for {name}. {usage}");
            };
            self.options.push((opt.long, value));
            break;
        }
        Ok(())
    }

    pub(crate) fn has(&self, long: &str) -> bool {
        self.options.iter().any(|(name, _)| *name == long)
    }

    /// The last value wins, as in Docker.
    pub(crate) fn get<'a>(&'a self, long: &'a str) -> Option<&'a str> {
        self.all(long).last()
    }

    pub(crate) fn all<'a>(&'a self, long: &'a str) -> impl Iterator<Item = &'a str> {
        self.options
            .iter()
            .filter(move |(name, _)| *name == long)
            .map(|(_, value)| value.as_str())
    }

    pub(crate) fn names(&self, least: usize, most: usize) -> Result<&[String]> {
        ensure!((least..=most).contains(&self.names.len()), "{}", self.usage);
        Ok(&self.names)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Args> {
        let known = [
            Opt::flag("--force", Some("-f")),
            Opt::flag("--volumes", Some("-v")),
            Opt::value("--time", Some("-t")),
        ];
        let args = text.split_whitespace().map(str::to_owned).collect();
        Args::parse(args, "usage: x", &known)
    }

    #[test]
    fn accepts_every_docker_form() {
        for text in [
            "-fv -t 3 web",
            "-fvt3 web",
            "--force -v --time=3 web",
            "web -f --volumes --time 3",
            "-t 9 -f -v -t=3 web",
        ] {
            let args = parse(text).unwrap();
            assert!(args.has("--force") && args.has("--volumes"), "{text}");
            assert_eq!(args.get("--time"), Some("3"), "{text}");
            assert_eq!(args.names(1, 1).unwrap(), ["web"], "{text}");
        }
        let args = parse("-f -- -t").unwrap();
        assert_eq!(args.names(1, 1).unwrap(), ["-t"]);
    }

    #[test]
    fn rejects_unknown_or_incomplete_options() {
        for text in ["-x web", "--fast web", "web -t", "--time", "--force=1 web"] {
            let error = parse(text).unwrap_err().to_string();
            assert!(error.contains("usage: x"), "{text}: {error}");
        }
        assert!(parse("").unwrap().names(1, 1).is_err());
        assert!(parse("a b").unwrap().names(1, 1).is_err());
    }
}
