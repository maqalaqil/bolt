//! `bolt volume`: manage the local volumes of a store without a server.
use super::{
    driver, missing, remove_volume, remove_volume_if, trash, volume, volume_info, volume_names,
    Declared, Removed, VolumeLabels, ANONYMOUS,
};
use crate::api::labels;
use anyhow::{bail, ensure, Context, Result};
use std::{
    ffi::OsString,
    io::{self, Write},
    path::Path,
};

const USAGE: &str = "usage: bolt volume create [--label KEY[=VALUE]]... [-o KEY=VALUE]... NAME | ls [--filter label=KEY[=VALUE]]... | inspect NAME | rm [-f] NAME... | prune [-a] [-f] [--filter label[!]=KEY[=VALUE]]...";

fn options<'a>(
    args: &[&'a str],
    mut apply: impl FnMut(&str, &str) -> Result<()>,
) -> Result<Option<&'a str>> {
    let mut name = None;
    let mut args = args.iter().copied();
    while let Some(arg) = args.next() {
        if !arg.starts_with('-') {
            ensure!(name.replace(arg).is_none(), USAGE);
            continue;
        }
        let (flag, inline) = arg
            .split_once('=')
            .map_or((arg, None), |(k, v)| (k, Some(v)));
        apply(flag, inline.or_else(|| args.next()).context(USAGE)?)?;
    }
    Ok(name)
}

pub fn execute(store: &Path, args: Vec<OsString>) -> Result<i32> {
    // Volumes can belong to any container user.
    crate::runtime::identity::enter(store)?;
    let args = args
        .iter()
        .map(|arg| arg.to_str().context("expected UTF-8 volume arguments"))
        .collect::<Result<Vec<_>>>()?;
    match args.as_slice() {
        ["ls", args @ ..] => {
            let mut filter = labels::Filter::default();
            let name = options(args, |flag, value| {
                ensure!(matches!(flag, "-f" | "--filter"), USAGE);
                filter.push(
                    value
                        .strip_prefix("label=")
                        .context("expected label=KEY[=VALUE]")?,
                )
            })?;
            ensure!(name.is_none(), USAGE);
            for name in volume_names(store, usize::MAX)? {
                if !filter.is_empty() {
                    // Hold a shared lease while checking metadata, just as
                    // inspect does. Another CLI may remove a listed name.
                    match volume_info(store, &name, None) {
                        Ok((info, _)) if filter.matches(&info.labels) => (),
                        Ok(_) => continue,
                        Err(e) if missing(&e) => continue,
                        Err(e) => return Err(e),
                    }
                }
                println!("{name}");
            }
        }
        ["create", args @ ..] => {
            let mut declared = Declared::default();
            let name = options(args, |flag, pair| {
                let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
                let map = match flag {
                    "-l" | "--label" => &mut declared.labels,
                    "-o" | "--opt" => &mut declared.options,
                    "-d" | "--driver" => {
                        ensure!(pair == "local", "only the local volume driver is supported");
                        return Ok(());
                    }
                    _ => bail!(USAGE),
                };
                ensure!(
                    map.insert(key.to_owned(), value.to_owned()).is_none(),
                    "duplicate volume label or option {key:?}"
                );
                Ok(())
            })?
            .context(USAGE)?;
            labels::validate(&declared.labels)?;
            labels::validate(&declared.options).context("invalid volume options")?;
            driver::validate(&declared.options)?;
            volume(store, name, Some(&declared), false)?;
            println!("{name}");
        }
        ["inspect", name] => {
            let (info, _) = volume_info(store, name, None)?;
            println!("{}", serde_json::json!([info]));
        }
        ["rm", names @ ..] => {
            let force = matches!(names.first(), Some(&("-f" | "--force")));
            let names = &names[usize::from(force)..];
            ensure!(!names.is_empty(), USAGE);
            let mut code = 0;
            for name in names {
                let files = |removed| match removed {
                    Removed::Files(item) => trash::purge(store, &[item]).map(drop),
                    Removed::Done => Ok(()),
                };
                match remove_volume(store, name).and_then(files) {
                    Ok(()) => println!("{name}"),
                    // Like Docker, force only tolerates a missing volume and
                    // one failure does not keep the others.
                    Err(e) if force && missing(&e) => (),
                    Err(e) => {
                        eprintln!("bolt: removing volume {name:?}: {e:#}");
                        code = 125;
                    }
                }
            }
            return Ok(code);
        }
        ["prune", args @ ..] => prune(store, args)?,
        _ => bail!(USAGE),
    }
    Ok(0)
}

#[derive(Default)]
struct Selection {
    all: bool,
    force: bool,
    include: labels::Filter,
    exclude: labels::Filter,
}

impl Selection {
    fn parse(args: &[&str]) -> Result<Self> {
        let mut selection = Self::default();
        let mut args = args.iter().copied();
        while let Some(arg) = args.next() {
            let filter = match arg {
                "-a" | "--all" => {
                    selection.all = true;
                    continue;
                }
                "-f" | "--force" => {
                    selection.force = true;
                    continue;
                }
                "--filter" => args.next().context(USAGE)?,
                _ => arg.strip_prefix("--filter=").context(USAGE)?,
            };
            if let Some(label) = filter.strip_prefix("label!=") {
                selection.exclude.push(label)?;
            } else {
                let label = filter.strip_prefix("label=").context(
                    "expected label=KEY[=VALUE] or label!=KEY[=VALUE] as a prune filter",
                )?;
                selection.include.push(label)?;
            }
        }
        Ok(selection)
    }

    fn matches(&self, labels: &VolumeLabels) -> bool {
        (self.all || labels.contains_key(ANONYMOUS))
            && self.include.matches(labels)
            && (self.exclude.is_empty() || !self.exclude.matches(labels))
    }

    fn confirmed(&self) -> Result<bool> {
        if self.force {
            return Ok(true);
        }
        let kind = if self.all { "" } else { "anonymous " };
        print!(
            "This deletes all unused {kind}volumes that match, with their data. Continue? [y/N] "
        );
        io::stdout().flush()?;
        let mut answer = String::new();
        io::stdin().read_line(&mut answer)?;
        Ok(matches!(answer.trim(), "y" | "Y" | "yes"))
    }
}

/// Delete unused volumes. Running jobs and the containers of a server hold
/// theirs, so those stay.
fn prune(store: &Path, args: &[&str]) -> Result<()> {
    let selection = Selection::parse(args)?;
    if !selection.confirmed()? {
        return Ok(());
    }
    let mut files = Vec::new();
    let mut result = Ok(());
    for name in volume_names(store, usize::MAX)? {
        match remove_volume_if(store, &name, |labels| selection.matches(labels)) {
            Ok(Some(removed)) => {
                println!("{name}");
                if let Removed::Files(item) = removed {
                    files.push(item);
                }
            }
            Ok(None) => (),
            Err(e) if super::busy(&e) || missing(&e) => (),
            Err(e) => {
                result = Err(e).with_context(|| format!("removing volume {name:?}"));
                break;
            }
        }
    }
    // What was removed before an error still has files to delete.
    let size = trash::purge(store, &files)?;
    result?;
    println!("Total reclaimed space: {size} bytes");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_selects_anonymous_volumes_unless_asked_for_all() -> Result<()> {
        let labels = |keys: &[&str]| -> VolumeLabels {
            keys.iter()
                .map(|key| ((*key).to_owned(), String::new()))
                .collect()
        };
        let default = Selection::parse(&["-f"])?;
        assert!(default.force && default.matches(&labels(&[ANONYMOUS])));
        assert!(!default.matches(&labels(&["keep"])));
        let some = Selection::parse(&["--all", "--filter", "label=a", "--filter=label!=keep"])?;
        assert!(!some.force && some.matches(&labels(&["a"])));
        assert!(!some.matches(&labels(&["a", "keep"])));
        assert!(!some.matches(&labels(&["b"])));
        for bad in [
            &["--filter"][..],
            &["name"],
            &["--filter", "until=1h"],
            &["--filter", "label="],
        ] {
            assert!(Selection::parse(bad).is_err(), "{bad:?}");
        }
        Ok(())
    }
}
