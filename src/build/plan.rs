//! Turn a Dockerfile into the stages that the requested target needs.
use super::{
    dockerfile::{Dockerfile, Instruction, Kind},
    expand::{self, Env},
};
use anyhow::{bail, ensure, Context, Result};
use std::fmt;

/// Something valid that this engine cannot build. The caller may hand the
/// whole build to BuildKit, and tells the user why.
#[derive(Debug)]
pub struct Unsupported(pub String);

impl fmt::Display for Unsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unsupported {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Scratch,
    Image(String),
    Stage(usize),
}

#[derive(Debug)]
pub struct Stage {
    pub name: Option<String>,
    pub from: Source,
    pub steps: Vec<Instruction>,
}

#[derive(Debug)]
pub struct Plan {
    pub stages: Vec<Stage>,
    /// Needed stages, each after all the stages it uses.
    pub order: Vec<usize>,
    pub target: usize,
    /// ARG values from above the first FROM, and the platform arguments.
    pub globals: Env,
    pub escape: char,
}

const ARCH: &str = if cfg!(target_arch = "aarch64") {
    "arm64"
} else {
    "amd64"
};

/// The platform arguments that every Dockerfile can use.
fn platform_args(target: Option<&str>) -> Env {
    let mut env = Env::default();
    for prefix in ["BUILD", "TARGET"] {
        env.set(&format!("{prefix}PLATFORM"), &format!("linux/{ARCH}"));
        env.set(&format!("{prefix}OS"), "linux");
        env.set(&format!("{prefix}OSVERSION"), "");
        env.set(&format!("{prefix}ARCH"), ARCH);
        env.set(&format!("{prefix}VARIANT"), "");
    }
    env.set("TARGETSTAGE", target.unwrap_or("default"));
    env
}

/// Only the platform of this machine needs no emulation or other images.
pub fn native(platform: &str) -> bool {
    let platform = platform.to_ascii_lowercase();
    let wanted = platform.strip_prefix("linux/").unwrap_or(&platform);
    match ARCH {
        "arm64" => matches!(wanted, "arm64" | "arm64/v8" | "aarch64"),
        _ => matches!(wanted, "amd64" | "amd64/v1" | "x86_64" | "x86-64"),
    }
}

impl Plan {
    pub fn new(file: Dockerfile, args: &Env, target: Option<&str>) -> Result<Self> {
        let mut globals = platform_args(target);
        let predefined = globals.clone();
        let mut stages: Vec<Stage> = Vec::new();
        for step in file.instructions {
            let line = step.line;
            let Kind::From { image, name } = &step.kind else {
                match (stages.last_mut(), &step.kind) {
                    (Some(stage), _) => stage.steps.push(step),
                    (None, Kind::Arg(list)) => {
                        for (name, default) in list {
                            let value = match (args.get(name), default) {
                                (Some(value), _) => value.to_owned(),
                                (None, Some(text)) => expand::word(text, &globals, file.escape)?,
                                (None, None) => continue,
                            };
                            globals.set(name, &value);
                        }
                    }
                    (None, _) => bail!("line {line}: the first instruction must be FROM or ARG"),
                }
                continue;
            };
            step.allow(&["platform"])?;
            if let Some(platform) = step.flag("platform")? {
                let platform = expand::word(platform, &globals, file.escape)?;
                if !platform.is_empty() && !native(&platform) {
                    return Err(Unsupported(format!("line {line}: platform {platform}")).into());
                }
            }
            let image = expand::word(image, &globals, file.escape)
                .with_context(|| format!("Dockerfile line {line}"))?;
            ensure!(
                !image.is_empty(),
                "line {line}: the base image name is empty"
            );
            let earlier = stages
                .iter()
                .rposition(|s| s.name.as_deref() == Some(&*image.to_ascii_lowercase()));
            stages.push(Stage {
                name: name.clone(),
                from: match earlier {
                    Some(stage) => Source::Stage(stage),
                    None if image == "scratch" => Source::Scratch,
                    None => Source::Image(image),
                },
                steps: Vec::new(),
            });
        }
        ensure!(!stages.is_empty(), "the Dockerfile has no FROM instruction");
        let target = match target {
            Some(name) => find(&stages, name, stages.len())
                .with_context(|| format!("target stage {name:?} does not exist"))?,
            None => stages.len() - 1,
        };
        // A build argument with a platform name replaces the built-in value.
        for (name, _) in &predefined.0 {
            if let Some(value) = args.get(name) {
                globals.set(name, value);
            }
        }
        let mut plan = Self {
            stages,
            order: Vec::new(),
            target,
            globals,
            escape: file.escape,
        };
        plan.order = plan.sort()?;
        Ok(plan)
    }

    /// Where `--from` points, seen from one stage.
    pub fn source(&self, stage: usize, from: &str) -> Source {
        match find(&self.stages, from, stage) {
            Some(index) => Source::Stage(index),
            None if from == "scratch" => Source::Scratch,
            None => Source::Image(from.to_owned()),
        }
    }

    /// Whether the layers of this stage are part of the final image.
    pub fn publishes(&self, stage: usize) -> bool {
        let mut at = self.target;
        while at != stage {
            match self.stages[at].from {
                Source::Stage(next) => at = next,
                _ => return false,
            }
        }
        true
    }

    /// Names of the images that the needed stages start or copy from.
    pub fn images(&self) -> Result<Vec<String>> {
        let mut names = Vec::new();
        let mut add = |source| {
            if let Source::Image(name) = source {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        };
        for &index in &self.order {
            add(self.stages[index].from.clone());
            for step in &self.stages[index].steps {
                if let (Kind::Copy { .. }, Some(from)) = (&step.kind, step.flag("from")?) {
                    add(self.source(index, from));
                }
            }
        }
        Ok(names)
    }

    /// The earlier stages that one stage starts or copies from.
    pub fn needs(&self, stage: usize) -> Result<Vec<usize>> {
        let mut needed = Vec::new();
        if let Source::Stage(index) = self.stages[stage].from {
            needed.push(index);
        }
        for step in &self.stages[stage].steps {
            let mut names = Vec::new();
            match step.kind {
                Kind::Copy { .. } => names.extend(step.flag("from")?),
                Kind::Run(_) => {
                    for (flag, value) in &step.flags {
                        if flag == "mount" {
                            names.extend(mount_source(value.as_deref().unwrap_or_default()));
                        }
                    }
                }
                _ => {}
            }
            for name in names {
                if let Source::Stage(index) = self.source(stage, name) {
                    needed.push(index);
                }
            }
        }
        Ok(needed)
    }

    // Depth first without recursion, because the file controls the depth.
    fn sort(&self) -> Result<Vec<usize>> {
        let mut order = Vec::new();
        let mut open = vec![false; self.stages.len()];
        let mut done = vec![false; self.stages.len()];
        let mut stack = vec![(self.target, self.needs(self.target)?)];
        open[self.target] = true;
        while let Some((stage, needed)) = stack.last_mut() {
            if let Some(next) = needed.pop() {
                ensure!(
                    !open[next],
                    "stage {} depends on itself",
                    self.stages[next]
                        .name
                        .as_deref()
                        .unwrap_or("without a name")
                );
                if !done[next] {
                    open[next] = true;
                    stack.push((next, self.needs(next)?));
                }
                continue;
            }
            open[*stage] = false;
            done[*stage] = true;
            order.push(*stage);
            stack.pop();
        }
        Ok(order)
    }
}

fn mount_source(mount: &str) -> Option<&str> {
    mount.split(',').find_map(|part| part.strip_prefix("from="))
}

// Numbers only refer to earlier stages. Names may refer to later ones.
fn find(stages: &[Stage], name: &str, before: usize) -> Option<usize> {
    let lower = name.to_ascii_lowercase();
    stages
        .iter()
        .rposition(|stage| stage.name.as_deref() == Some(&lower))
        .or_else(|| name.parse().ok().filter(|index| *index < before))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(text: &str, args: &[(&str, &str)], target: Option<&str>) -> Result<Plan> {
        let mut env = Env::default();
        for (name, value) in args {
            env.set(name, value);
        }
        Plan::new(Dockerfile::parse(text)?, &env, target)
    }

    #[test]
    fn only_needed_stages_are_built_in_dependency_order() {
        let text = "ARG V=1\nFROM a:$V AS base\nFROM base AS unused\nFROM base AS tools\n\
                    FROM scratch\nCOPY --from=TOOLS /x /\nCOPY --from=late /y /\nCOPY --from=2 / /\n\
                    COPY --from=img:2 /z /\nFROM b AS late";
        let made = plan(text, &[("V", "2")], Some("3")).unwrap();
        assert_eq!(made.order.last(), Some(&3));
        assert_eq!(made.order.len(), 4);
        assert!(!made.order.contains(&1));
        assert_eq!(made.stages[0].from, Source::Image("a:2".into()));
        assert_eq!(made.stages[3].from, Source::Scratch);
        assert_eq!(made.source(3, "img:2"), Source::Image("img:2".into()));
        let made = plan(text, &[], None).unwrap();
        assert_eq!(made.order, [4]);
        let made = plan(text, &[], Some("Tools")).unwrap();
        assert_eq!(made.order, [0, 2]);
    }

    #[test]
    fn invalid_plans_are_errors() {
        for text in [
            "RUN x",
            "ARG A",
            "FROM $NONE",
            "FROM a AS a\nCOPY --from=b / /\nFROM a AS b\nCOPY --from=a / /",
            "FROM a AS a\nCOPY --from=a / /",
        ] {
            assert!(plan(text, &[], None).is_err(), "{text}");
        }
        assert!(plan("FROM a", &[], Some("b")).is_err());
        let error = plan("FROM --platform=windows/amd64 a", &[], None).unwrap_err();
        assert!(error.is::<Unsupported>());
        assert!(plan("FROM --platform=$TARGETPLATFORM a", &[], None).is_ok());
    }
}
