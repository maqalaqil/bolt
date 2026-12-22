//! Turn a Dockerfile into the stages that the requested target needs.
use super::{
    contexts::{self, Named},
    dockerfile::{self, Dockerfile, Instruction, Kind},
    expand::{self, Env},
    mount,
};
use crate::image::store::Platform;
use anyhow::{bail, ensure, Context, Result};
use std::{fmt, path::PathBuf};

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

/// An image that a stage starts or copies from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Image {
    pub name: String,
    pub platform: Platform,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Scratch,
    Image(Image),
    Stage(usize),
}

#[derive(Debug)]
pub struct Stage {
    pub name: Option<String>,
    pub from: Source,
    pub platform: Platform,
    pub steps: Vec<Instruction>,
    /// An extra build context that its COPY reads instead of the main one.
    pub context: Option<PathBuf>,
}

#[derive(Debug)]
pub struct Plan {
    pub stages: Vec<Stage>,
    /// Needed stages, each after all the stages it uses.
    pub order: Vec<usize>,
    pub target: usize,
    /// What the image is built for.
    pub platform: Platform,
    /// ARG values from above the first FROM, and the platform arguments.
    pub globals: Env,
    pub escape: char,
    /// What the command line puts in the place of stages and images.
    contexts: Vec<(String, Source)>,
}

/// The platform arguments that every Dockerfile can use.
fn platform_args(wanted: &Platform, target: Option<&str>) -> Env {
    let mut env = Env::default();
    for (prefix, platform) in [("BUILD", &Platform::native()), ("TARGET", wanted)] {
        env.set(&format!("{prefix}PLATFORM"), &platform.to_string());
        env.set(&format!("{prefix}OS"), "linux");
        env.set(&format!("{prefix}OSVERSION"), "");
        env.set(&format!("{prefix}ARCH"), &platform.architecture);
        let variant = platform.variant.as_deref().unwrap_or_default();
        env.set(&format!("{prefix}VARIANT"), variant);
    }
    env.set("TARGETSTAGE", target.unwrap_or("default"));
    env
}

/// A platform as a person writes it. One spelling stays for each of them.
pub fn platform(text: &str) -> Result<Platform> {
    let text = text.trim().to_ascii_lowercase();
    if text.contains(',') {
        return Err(Unsupported("several platforms in one build".into()).into());
    }
    let text = match text.as_str() {
        "linux" => return Ok(Platform::native()),
        "x86-64" => "linux/amd64".into(),
        "x86_64" => "linux/amd64".into(),
        other if other.contains('/') && !other.starts_with("arm") => other.to_owned(),
        other => format!("linux/{other}"),
    };
    let text = text.replacen("/x86_64", "/amd64", 1);
    if !text.starts_with("linux/") {
        return Err(Unsupported(format!("platform {text}")).into());
    }
    let mut platform = Platform::parse(&text)?;
    let default = match platform.architecture.as_str() {
        "arm64" => Some("v8"),
        "amd64" => Some("v1"),
        "arm" if platform.variant.is_none() => {
            platform.variant = Some("v7".into());
            None
        }
        _ => None,
    };
    if platform.variant.as_deref() == default {
        platform.variant = None;
    }
    Ok(platform)
}

impl Plan {
    pub fn new(
        file: Dockerfile,
        args: &Env,
        target: Option<&str>,
        wanted: &Platform,
        named: &[(String, Named)],
    ) -> Result<Self> {
        let escape = file.escape;
        Self::with_expansion(file, args, target, wanted, named, |_, _, text, env| {
            expand::word(text, env, escape)
        })
    }

    /// Let an outline record which global ARGs each FROM or default uses.
    /// The callback receives the line and, for a global ARG default, its
    /// index within that line. Stage ARGs belong to State.
    pub(super) fn with_expansion(
        file: Dockerfile,
        args: &Env,
        target: Option<&str>,
        wanted: &Platform,
        named: &[(String, Named)],
        mut expand: impl FnMut(usize, Option<usize>, &str, &Env) -> Result<String>,
    ) -> Result<Self> {
        // Every directory becomes a stage behind those of the file.
        let steps = file.instructions.iter();
        let mut count = steps
            .filter(|step| matches!(step.kind, Kind::From { .. }))
            .count();
        let mut directories = Vec::new();
        let mut contexts = Vec::new();
        for (name, source) in named {
            let source = match source {
                Named::Image(image) => Source::Image(Image {
                    name: image.clone(),
                    platform: wanted.clone(),
                }),
                Named::Directory(path) => {
                    directories.push(path.clone());
                    count += 1;
                    Source::Stage(count - 1)
                }
            };
            contexts.push((name.clone(), source));
        }
        let mut globals = platform_args(wanted, target);
        let predefined = globals.clone();
        let mut stages: Vec<Stage> = Vec::new();
        let mut replaced = false;
        for step in file.instructions {
            let line = step.line;
            let Kind::From { image, name } = &step.kind else {
                match (stages.last_mut(), &step.kind) {
                    (Some(_), _) if replaced => {}
                    (Some(stage), _) => stage.steps.push(step),
                    (None, Kind::Arg(list)) => {
                        for (column, (name, default)) in list.iter().enumerate() {
                            let value = match (args.get(name), default) {
                                (Some(value), _) => value.to_owned(),
                                (None, Some(text)) => expand(line, Some(column), text, &globals)?,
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
            let own = match step.flag("platform")? {
                Some(text) => expand(line, None, text, &globals)?,
                None => String::new(),
            };
            let own = match own.as_str() {
                "" => None,
                text => Some(platform(text).with_context(|| format!("Dockerfile line {line}"))?),
            };
            let image = expand(line, None, image, &globals)
                .with_context(|| format!("Dockerfile line {line}"))?;
            ensure!(
                !image.is_empty(),
                "line {line}: the base image name is empty"
            );
            let earlier = stages
                .iter()
                .rposition(|s| s.name.as_deref() == Some(&*image.to_ascii_lowercase()));
            let whole = name
                .as_deref()
                .and_then(|name| contexts::find(&contexts, name));
            replaced = whole.is_some();
            let given = whole.or_else(|| match earlier {
                Some(_) => None,
                None => contexts::find(&contexts, &image),
            });
            let earlier = earlier.filter(|_| !replaced);
            let steps = match earlier {
                Some(stage) => triggers(&stages[stage], file.escape)?,
                None => Vec::new(),
            };
            let platform = match earlier {
                Some(stage) => stages[stage].platform.clone(),
                None => own.unwrap_or_else(|| wanted.clone()),
            };
            let given = given.map(|(_, source)| match source {
                Source::Image(image) => Source::Image(Image {
                    name: image.name.clone(),
                    platform: platform.clone(),
                }),
                other => other.clone(),
            });
            stages.push(Stage {
                name: name.clone(),
                from: match (given, earlier) {
                    (Some(source), _) => source,
                    (None, Some(stage)) => Source::Stage(stage),
                    (None, None) if image == "scratch" => Source::Scratch,
                    (None, None) => Source::Image(Image {
                        name: image,
                        platform: platform.clone(),
                    }),
                },
                platform,
                steps,
                context: None,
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
        for path in directories {
            stages.push(Stage {
                name: None,
                from: Source::Scratch,
                platform: wanted.clone(),
                steps: vec![dockerfile::parse_instruction("COPY . /", 0, file.escape)?],
                context: Some(path),
            });
        }
        let mut plan = Self {
            stages,
            contexts,
            order: Vec::new(),
            target,
            platform: wanted.clone(),
            globals,
            escape: file.escape,
        };
        plan.order = plan.sort()?;
        Ok(plan)
    }

    /// End the target stage with a LABEL instruction.
    pub fn label(&mut self, labels: &[(String, String)]) {
        if labels.is_empty() {
            return;
        }
        // These values are final. Keep them from being expanded again.
        let literal = |text: &str| {
            let mut out = String::new();
            for c in text.chars() {
                if matches!(c, '$' | '"' | '\'') || c == self.escape {
                    out.push(self.escape);
                }
                out.push(c);
            }
            out
        };
        let pairs: Vec<_> = labels
            .iter()
            .map(|(name, value)| (literal(name), literal(value)))
            .collect();
        self.stages[self.target].steps.push(Instruction {
            line: 0,
            text: "LABEL".into(),
            flags: Vec::new(),
            heredocs: Vec::new(),
            kind: Kind::Label(pairs),
        });
    }

    /// Start every stage that uses this image with its ONBUILD instructions.
    pub fn trigger(&mut self, image: &Image, list: &serde_json::Value) -> Result<()> {
        let mut steps = Vec::new();
        for text in list.as_array().into_iter().flatten() {
            let text = text.as_str().context("invalid OnBuild in the base image")?;
            steps.push(parse_trigger(text, self.escape)?);
        }
        if steps.is_empty() {
            return Ok(());
        }
        for stage in &mut self.stages {
            if matches!(&stage.from, Source::Image(from) if from == image) {
                stage.steps.splice(..0, steps.iter().cloned());
            }
        }
        self.order = self.sort()?;
        Ok(())
    }

    /// Where `--from` points, seen from one stage.
    pub fn source(&self, stage: usize, from: &str) -> Source {
        if let Some(index) = find(&self.stages, from, stage) {
            return Source::Stage(index);
        }
        match contexts::find(&self.contexts, from) {
            Some((_, source)) => source.clone(),
            None if from == "scratch" => Source::Scratch,
            None => Source::Image(Image {
                name: from.to_owned(),
                platform: self.platform.clone(),
            }),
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

    /// The images that the needed stages start or copy from.
    pub fn images(&self) -> Result<Vec<Image>> {
        let mut images = Vec::new();
        let mut add = |source| {
            if let Source::Image(image) = source {
                if !images.contains(&image) {
                    images.push(image);
                }
            }
        };
        for &index in &self.order {
            add(self.stages[index].from.clone());
            for step in &self.stages[index].steps {
                for from in origins(step)? {
                    add(self.source(index, from));
                }
            }
        }
        Ok(images)
    }

    /// The earlier stages that one stage starts or copies from.
    pub fn needs(&self, stage: usize) -> Result<Vec<usize>> {
        let mut needed = Vec::new();
        if let Source::Stage(index) = self.stages[stage].from {
            needed.push(index);
        }
        for step in &self.stages[stage].steps {
            for name in origins(step)? {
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

fn parse_trigger(text: &str, escape: char) -> Result<Instruction> {
    dockerfile::parse_instruction(text, 0, escape).with_context(|| format!("ONBUILD {text}"))
}

/// What a stage leaves for the next one that starts from it.
fn triggers(stage: &Stage, escape: char) -> Result<Vec<Instruction>> {
    stage
        .steps
        .iter()
        .filter_map(|step| match &step.kind {
            Kind::Onbuild(text) => Some(parse_trigger(text, escape)),
            _ => None,
        })
        .collect()
}

/// The stages or images that one instruction reads.
fn origins(step: &Instruction) -> Result<Vec<&str>> {
    Ok(match step.kind {
        Kind::Copy { .. } => step.flag("from")?.into_iter().collect(),
        Kind::Run(_) => step
            .flags
            .iter()
            .filter(|(flag, _)| flag == "mount")
            .filter_map(|(_, value)| mount::origin(value.as_deref()?))
            .collect(),
        _ => Vec::new(),
    })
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
        Plan::new(
            Dockerfile::parse(text)?,
            &env,
            target,
            &Platform::native(),
            &[],
        )
    }

    fn image(name: &str) -> Image {
        Image {
            name: name.into(),
            platform: Platform::native(),
        }
    }

    fn names(plan: &Plan) -> Vec<String> {
        let images = plan.images().unwrap();
        images.into_iter().map(|image| image.name).collect()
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
        assert_eq!(made.stages[0].from, Source::Image(image("a:2")));
        assert_eq!(made.stages[3].from, Source::Scratch);
        assert_eq!(made.source(3, "img:2"), Source::Image(image("img:2")));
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

    #[test]
    fn extra_labels_are_literal() {
        let file = Dockerfile::parse("FROM scratch AS a\nFROM a\nENV x=1").unwrap();
        let mut plan =
            Plan::new(file, &Env::default(), Some("a"), &Platform::native(), &[]).unwrap();
        plan.label(&[("k y".into(), "$x \"q\" 'r' \\n".into())]);
        assert!(plan.stages[1].steps.len() == 1);
        let Kind::Label(pairs) = &plan.stages[0].steps[0].kind else {
            panic!("no label")
        };
        let mut env = Env::default();
        env.set("x", "wrong");
        let word = |text: &str| expand::word(text, &env, '\\').unwrap();
        assert_eq!(word(&pairs[0].0), "k y");
        assert_eq!(word(&pairs[0].1), "$x \"q\" 'r' \\n");
    }

    #[test]
    fn the_command_line_can_replace_stages_and_images() {
        let text = "FROM golang AS tools\nRUN old\nFROM alpine\nCOPY --from=tools /a /\n\
                    COPY --from=docs /b /\nRUN --mount=from=other:1,target=/o x\nFROM docs AS last";
        let named = |list: &[&str]| {
            let contexts: Vec<_> = list
                .iter()
                .map(|text| contexts::parse(text).unwrap())
                .collect();
            let file = Dockerfile::parse(text).unwrap();
            Plan::new(
                file,
                &Env::default(),
                Some("1"),
                &Platform::native(),
                &contexts,
            )
            .unwrap()
        };
        let made = named(&[
            "tools=docker-image://t:2",
            "docs=/",
            "alpine=docker-image://a:3",
        ]);
        assert_eq!(made.stages[0].from, Source::Image(image("t:2")));
        assert!(made.stages[0].steps.is_empty());
        assert_eq!(made.stages[1].from, Source::Image(image("a:3")));
        assert_eq!(made.source(1, "docs"), Source::Stage(3));
        assert_eq!(made.stages[2].from, Source::Stage(3));
        assert_eq!(made.stages[3].context.as_deref(), Some("/".as_ref()));
        assert_eq!((made.stages.len(), made.target), (4, 1));
        assert_eq!(made.order, [3, 0, 1]);
        let mut images = names(&made);
        images.sort();
        assert_eq!(images, ["a:3", "other:1", "t:2"]);
        // What nothing uses changes nothing.
        assert_eq!(named(&["unused=/"]).stages[0].steps.len(), 1);
    }

    #[test]
    fn triggers_run_first_and_add_their_own_dependencies() {
        let text = "FROM a AS one\nONBUILD COPY --from=tools /t /t\nFROM b AS tools\n\
                    FROM one\nRUN --mount=type=bind,from=img,target=/x true";
        let mut made = plan(text, &[], None).unwrap();
        // Only the last stage needs the others, which do not need each other.
        assert_eq!((made.order.len(), made.order[2]), (3, 2));
        assert_eq!(made.stages[2].steps.len(), 2);
        let sorted = |plan: &Plan| {
            let mut names = names(plan);
            names.sort();
            names
        };
        assert_eq!(sorted(&made), ["a", "b", "img"]);
        let list = serde_json::json!(["COPY --from=more /m /m"]);
        made.trigger(&image("b"), &list).unwrap();
        assert_eq!(sorted(&made), ["a", "b", "img", "more"]);
        assert!(made
            .trigger(&image("a"), &serde_json::json!(["NOPE"]))
            .is_err());
        let list = serde_json::json!(["COPY --from=2 / /"]);
        made.trigger(&image("a"), &list).unwrap();
    }

    #[test]
    fn platforms_have_one_spelling_and_reach_their_stages() {
        for (text, expected) in [
            ("linux/arm64/v8", "linux/arm64"),
            ("linux/amd64/v1", "linux/amd64"),
            ("linux/amd64/v3", "linux/amd64/v3"),
            ("Linux/x86_64", "linux/amd64"),
            ("arm64", "linux/arm64"),
            ("arm/v6", "linux/arm/v6"),
            ("linux/arm", "linux/arm/v7"),
            ("linux/riscv64", "linux/riscv64"),
        ] {
            assert_eq!(platform(text).unwrap().to_string(), expected);
        }
        for text in ["windows/amd64", "linux/amd64,linux/arm64"] {
            assert!(platform(text).unwrap_err().is::<Unsupported>());
        }
        assert!(platform("linux/").is_err());
        let text = "FROM --platform=$BUILDPLATFORM tools AS t\nFROM t AS u\nFROM base\n\
                    COPY --from=u / /\nCOPY --from=img / /";
        let file = Dockerfile::parse(text).unwrap();
        let wanted = platform("linux/s390x").unwrap();
        let plan = Plan::new(file, &Env::default(), None, &wanted, &[]).unwrap();
        assert_eq!(plan.stages[1].platform, Platform::native());
        assert_eq!(plan.stages[2].platform, wanted);
        assert_eq!(plan.globals.get("TARGETARCH"), Some("s390x"));
        let images = plan.images().unwrap();
        assert_eq!(images[0], image("tools"));
        assert!(images[1..].iter().all(|image| image.platform == wanted));
        assert_eq!(images.len(), 3);
    }
}
