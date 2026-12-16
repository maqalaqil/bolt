//! `down`: remove what belongs to a project.
use super::{
    commands::{say, seconds, Target},
    engine::{encode, status, Engine},
    state::{self, Container},
    variables,
};
use crate::cli::args::{Args, Opt};
use anyhow::{ensure, Result};
use std::collections::BTreeSet;

impl Target<'_> {
    pub fn down(&self, args: Vec<String>) -> Result<i32> {
        let usage = "usage: bolt compose down [-v] [--rmi local|all] [--remove-orphans] [-t SECONDS] [SERVICE...]";
        let known = [
            Opt::flag("--volumes", Some("-v")),
            Opt::flag("--remove-orphans", None),
            Opt::value("--rmi", None),
            Opt::value("--timeout", Some("-t")),
        ];
        let args = Args::parse(args, usage, &known)?;
        let names = args.names(0, usize::MAX)?;
        let grace = args.get("--timeout").map(seconds).transpose()?;
        let rmi = args.get("--rmi");
        ensure!(matches!(rmi, None | Some("local" | "all")), usage);
        let mut engine = Engine::new(self.base);
        let mut found = self.containers(&mut engine, names)?;
        let all = self.all(&mut engine)?;
        if names.is_empty() {
            // Without a file, everything with the project's name goes.
            let known = |c: &Container| {
                self.declared.is_empty()
                    || args.has("--remove-orphans")
                    || self.declared.contains(c.service())
            };
            found = all.into_iter().filter(known).collect();
        }
        self.ordered(&found, true, |engine, container| {
            state::stop(engine, &container.id, grace)?;
            state::remove(engine, &container.id, args.has("--volumes"))?;
            say(container, "Removed");
            Ok(())
        })?;
        if names.is_empty() {
            for name in state::owned(&mut engine, "networks", self.project)?.keys() {
                let path = format!("/networks/{}", encode(name));
                match engine.call("DELETE", &path, None) {
                    Err(e) if status(&e) == Some(404) => (),
                    // Other containers can still use it, as in Docker.
                    Err(e) if status(&e) == Some(403) => {
                        eprintln!("bolt: warning: network {name} is still in use");
                    }
                    result => {
                        result?;
                        eprintln!(" Network {name}  Removed");
                    }
                }
            }
            if args.has("--volumes") {
                let labelled = state::owned(&mut engine, "volumes", self.project)?;
                for name in labelled.keys().chain(self.old_volumes) {
                    engine.call("DELETE", &format!("/volumes/{}", encode(name)), None)?;
                    eprintln!(" Volume {name}  Removed");
                }
                variables::clear(self.base, self.project)?;
            }
        }
        if let Some(scope) = rmi {
            self.remove_images(&mut engine, &found, scope)?;
        }
        Ok(0)
    }

    /// `local` keeps images that have a name of their own in the file.
    fn remove_images(&self, engine: &mut Engine, found: &[Container], scope: &str) -> Result<()> {
        let images: BTreeSet<&str> = found
            .iter()
            .filter(|c| {
                let own = format!("{}-{}", self.project, c.service());
                scope == "all" || c.image.split(':').next() == Some(&own)
            })
            .map(|c| c.image.as_str())
            .collect();
        for image in images {
            match engine.call("DELETE", &format!("/images/{}", encode(image)), None) {
                Err(e) if matches!(status(&e), Some(404 | 409)) => {
                    eprintln!("bolt: warning: image {image}: {e}");
                }
                result => {
                    result?;
                    eprintln!(" Image {image}  Removed");
                }
            }
        }
        Ok(())
    }
}
