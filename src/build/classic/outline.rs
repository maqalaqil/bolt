//! Buildx frontend.outline. No image lookup, credentials, or filesystem access.
use super::{
    super::{
        dockerfile::MAX_FILE,
        expand,
        plan::Source,
        state::{Action, State},
    },
    descriptions, engine, mount, Env, Kind, Options, Plan, Platform,
};
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

type Position = (usize, usize);
type Mounts = HashMap<String, (Position, bool)>;

fn inputs(title: &str, mounts: Mounts, table: &mut String) -> Vec<Value> {
    let mut entries: Vec<_> = mounts.into_iter().collect();
    entries.sort_by_key(|(_, (position, _))| *position);
    let mut rows = Vec::new();
    if !entries.is_empty() {
        table.push_str(&format!("{title}\tREQUIRED\n"));
        for (name, (_, required)) in entries {
            let flag = if required { "true" } else { "" };
            table.push_str(&format!("{name}\t{flag}\n"));
            rows.push(json!({"name": name, "required": required}));
        }
        table.push('\n');
    }
    rows
}

pub(crate) fn outline(text: &str, options: &Options) -> Result<(String, String)> {
    ensure!(
        options.remote.is_none() && options.contexts.is_empty(),
        "an outline needs a single local build context"
    );
    let file = engine::parse(text)?;
    let comments = descriptions(text, &file);
    let mut from = Vec::new();
    let mut globals: HashMap<String, Vec<Position>> = HashMap::new();
    for step in &file.instructions {
        match &step.kind {
            Kind::From { .. } => from.push(step.line),
            Kind::Arg(list) if from.is_empty() => {
                for (index, (name, default)) in list.iter().enumerate() {
                    let positions = globals.entry(name.clone()).or_default();
                    // A bare redeclaration leaves an existing binding intact.
                    if default.is_some() || positions.is_empty() {
                        positions.push((step.line, index));
                    }
                }
            }
            _ => {}
        }
    }

    // Record references during real expansion so overrides, quoting, and
    // transitive defaults agree with the builder's stage selection.
    let given = Env(options.args.clone());
    let platform = options.platform.clone().unwrap_or_else(Platform::native);
    let escape = file.escape;
    // Limit the total expansion, too. A single large ARG can be reused by
    // many small declarations in a local Dockerfile.
    let mut remaining = MAX_FILE as usize;
    let mut charge = |bytes: usize| -> Result<()> {
        ensure!(
            bytes <= remaining,
            "the expanded build outline is too large"
        );
        remaining -= bytes;
        Ok(())
    };
    let mut bases: HashMap<usize, Vec<String>> = HashMap::new();
    let mut defaults = HashMap::new();
    let plan = Plan::with_expansion(
        file,
        &given,
        options.target.as_deref(),
        &platform,
        &[],
        |line, column, text, env| {
            let mut names = Vec::new();
            let value = expand::tracking(text, env, escape, Some(&mut names))?;
            charge(value.len())?;
            if let Some(column) = column {
                defaults.insert((line, column), (value.clone(), names));
            } else {
                bases.entry(line).or_default().extend(names);
            }
            Ok(value)
        },
    )?;

    let mut args = HashMap::new();
    let mut secrets = Mounts::new();
    let mut ssh = Mounts::new();
    let mut used = Vec::new();
    let mut states: HashMap<usize, State> = HashMap::new();
    // Drop each inherited environment as soon as its last child starts.
    let mut children = vec![0usize; plan.stages.len()];
    for &index in &plan.order {
        if let Source::Stage(parent) = plan.stages[index].from {
            children[parent] += 1;
        }
    }
    for &index in &plan.order {
        let stage = &plan.stages[index];
        if let Some(names) = bases.remove(&from[index]) {
            used.extend(names.into_iter().map(|name| (name, (from[index], 0))));
        }
        let mut state = match stage.from {
            Source::Stage(parent) => {
                let state = states[&parent].inherit();
                children[parent] -= 1;
                if children[parent] == 0 {
                    states.remove(&parent);
                }
                state
            }
            _ => State::new(None, escape),
        };
        let mut declared = HashMap::new();
        for step in &stage.steps {
            match &step.kind {
                Kind::Arg(list) => {
                    state.apply(step, &given, &plan.globals)?;
                    for (column, (name, default)) in list.iter().enumerate() {
                        let value = if default.is_none() && given.get(name).is_none() {
                            // State also contains ENV and the default PATH. A bare ARG
                            // keeps an earlier binding or starts unset, never copying
                            // an unrelated environment variable into client metadata.
                            let Some(value) = plan.globals.get(name) else {
                                declared
                                    .entry(name.clone())
                                    .or_insert_with(|| ((step.line, column), String::new()));
                                continue;
                            };
                            if globals.contains_key(name) {
                                used.push((name.clone(), (step.line, column)));
                                declared.remove(name);
                                args.remove(name);
                                continue;
                            }
                            value
                        } else {
                            state.argument(name).unwrap_or_default()
                        };
                        charge(value.len())?;
                        declared.insert(name.clone(), ((step.line, column), value.to_owned()));
                    }
                }
                Kind::Env(_) | Kind::Workdir(_) => {
                    let applied = state.apply(step, &given, &plan.globals)?;
                    charge(applied.history.len())?;
                }
                Kind::Run(_) if step.flags.iter().any(|(name, _)| name == "mount") => {
                    let Action::Run(run) = state.apply(step, &given, &plan.globals)?.action else {
                        unreachable!()
                    };
                    for (column, mount) in run.mounts.into_iter().enumerate() {
                        let (entries, id, required) = match mount.kind {
                            mount::Kind::Secret { id, required, .. } => {
                                (&mut secrets, id, required)
                            }
                            mount::Kind::Ssh { id, required } => (&mut ssh, id, required),
                            _ => continue,
                        };
                        ensure!(
                            !id.contains(char::is_control),
                            "invalid mount ID in outline"
                        );
                        charge(id.len())?;
                        let entry = entries.entry(id).or_insert(((step.line, column), false));
                        entry.1 |= required;
                    }
                }
                _ => {}
            }
        }
        args.extend(declared);
        if children[index] != 0 {
            states.insert(index, state);
        }
    }

    // Bind each reference to the declaration in scope when it was
    // expanded. A later ARG can change future defaults, never earlier ones.
    let mut visited = HashSet::new();
    while let Some((name, before)) = used.pop() {
        let Some(positions) = globals.get(&name) else {
            continue;
        };
        let end = positions.partition_point(|&position| position < before);
        let Some(&position) = positions[..end].last() else {
            continue;
        };
        if !visited.insert(position) {
            continue;
        }
        let value = if let Some((value, names)) = defaults.remove(&position) {
            used.extend(names.into_iter().map(|name| (name, position)));
            value
        } else if end == positions.len() {
            plan.globals.get(&name).unwrap_or_default().to_owned()
        } else {
            given.get(&name).unwrap_or_default().to_owned()
        };
        // One row per name, preferring an explicit stage declaration or the
        // latest global declaration actually referenced by the target.
        if args.get(&name).is_none_or(|(at, _)| *at < position) {
            args.insert(name, (position, value));
        }
    }

    let name = plan.stages[plan.target].name.as_deref().unwrap_or_default();
    let doc = |line, name: &str| comments.get(&(line, name)).copied().unwrap_or_default();
    let description = doc(from[plan.target], name);
    let mut table = String::new();
    if !name.is_empty() {
        table.push_str(&format!("TARGET:\t{name}\n"));
        if !description.is_empty() {
            table.push_str(&format!("DESCRIPTION:\t{description}\n"));
        }
        table.push('\n');
    }
    let mut args: Vec<_> = args.into_iter().collect();
    args.sort_by_key(|(_, (position, _))| *position);
    let mut rows = Vec::new();
    if !args.is_empty() {
        table.push_str("BUILD ARG\tVALUE\tDESCRIPTION\n");
        for (name, ((line, _), value)) in args {
            ensure!(
                !value.contains(char::is_control),
                "cannot display control characters in ARG {name}"
            );
            let description = doc(line, &name);
            table.push_str(&format!("{name}\t{value}\t{description}\n"));
            rows.push(json!({"name":name, "value":value, "description":description}));
        }
        table.push('\n');
    }
    let secrets = inputs("SECRET", secrets, &mut table);
    let ssh = inputs("SSH", ssh, &mut table);
    let metadata =
        json!({"name":name, "description":description, "args":rows, "secrets":secrets, "ssh":ssh});
    Ok((metadata.to_string(), table))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_selected_target_and_its_dependencies_supply_inputs() {
        let text = r#"
# VERSION Base version
ARG VERSION=1
ARG BASE=demo:${VERSION}
ARG UNRELATED=no
FROM $BASE AS tools
ARG BUILD=debug
RUN --mount=type=secret,id=registry false
FROM scratch AS data
RUN --mount=type=ssh false
FROM scratch AS app
ENV FLAVOR=release
# package Assemble the package
FROM app AS package
# FORMAT Archive format
ARG FORMAT="$FLAVOR.tgz"
COPY --from=tools /tool /bin/
RUN --mount=from=data,target=/data --mount=type=secret,id=registry,required=true false
FROM scratch AS other
ARG PRIVATE=unused
RUN --mount=type=secret,id=unneeded false
"#;
        let options = Options {
            target: Some("PACKAGE".into()),
            ..Options::default()
        };
        let (json, table) = outline(text, &options).unwrap();
        let result: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(result["name"], "package");
        assert_eq!(result["description"], "Assemble the package");
        assert_eq!(
            result["args"],
            json!([
                {"name":"VERSION","value":"1","description":"Base version"},
                {"name":"BASE","value":"demo:1","description":""},
                {"name":"BUILD","value":"debug","description":""},
                {"name":"FORMAT","value":"release.tgz","description":"Archive format"}
            ])
        );
        assert_eq!(
            result["secrets"],
            json!([{"name":"registry","required":true}])
        );
        assert_eq!(result["ssh"], json!([{"name":"default","required":false}]));
        assert!(table.contains("registry\ttrue"));
        assert!(table.contains("FORMAT\trelease.tgz\tArchive format"));
        assert!(!json.contains("RUN") && !json.contains("sources"));
        assert!(!table.contains("unneeded"));
        let (json, _) = outline(text, &Options::default()).unwrap();
        let result: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(result["name"], "other");
        assert_eq!(result["args"].as_array().unwrap().len(), 1);
        assert_eq!(result["args"][0]["name"], "PRIVATE");
    }

    #[test]
    fn overrides_skip_unused_defaults_and_never_list_undeclared_values() {
        let text = "ARG VERSION=1\nARG BASE=demo:$VERSION\n# COLOR A color\nARG COLOR=green\nFROM ${BASE}\nARG COLOR\nARG MODE=fast\n";
        let options = Options {
            args: vec![
                ("MODE".into(), "slow".into()),
                ("BASE".into(), "scratch".into()),
                ("HTTP_PROXY".into(), "private".into()),
            ],
            ..Options::default()
        };
        let (json, table) = outline(text, &options).unwrap();
        assert!(!json.contains("VERSION"));
        assert!(!json.contains("private"));
        assert!(!table.contains("TARGET:"));
        assert!(table.contains("BASE\tscratch"));
        assert!(table.contains("COLOR\tgreen\tA color"));
        assert!(table.contains("MODE\tslow"));
    }

    #[test]
    fn a_bare_stage_redeclaration_keeps_the_previous_value() {
        let text = "FROM scratch\nARG X=foo\nARG X\nARG Y=$X\n";
        let (json, table) = outline(text, &Options::default()).unwrap();
        let result: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            result["args"],
            json!([
                {"name":"X","value":"foo","description":""},
                {"name":"Y","value":"foo","description":""}
            ])
        );
        assert!(table.contains("X\tfoo\t"));
    }

    #[test]
    fn bare_arguments_never_expose_unrelated_environment_values() {
        let text = "FROM scratch AS base\nENV COLOR=blue\nFROM base AS app\n\
                    ARG COLOR\nARG PATH\nARG TAG=old\nENV TAG=private\nARG TAG\n";
        let (json, table) = outline(text, &Options::default()).unwrap();
        let result: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            result["args"],
            json!([
                {"name":"COLOR","value":"","description":""},
                {"name":"PATH","value":"","description":""},
                {"name":"TAG","value":"old","description":""}
            ])
        );
        assert!(!table.contains("blue") && !table.contains("private"));
    }

    #[test]
    fn globals_resolve_at_the_reference_instead_of_the_last_declaration() {
        for declarations in [
            "# V Initial version\nARG V=one\nARG BASE=demo:$V\n# V Later version\nARG V=two",
            "# V Initial version\nARG V=one BASE=demo:$V V=two",
        ] {
            let text = format!("{declarations}\nFROM $BASE\n");
            let (json, table) = outline(&text, &Options::default()).unwrap();
            let result: Value = serde_json::from_str(&json).unwrap();
            assert_eq!(
                result["args"],
                json!([
                    {"name":"V","value":"one","description":"Initial version"},
                    {"name":"BASE","value":"demo:one","description":""}
                ])
            );
            assert!(!table.contains("two"));
        }
    }

    #[test]
    fn invalid_or_remote_outlines_are_rejected_before_building() {
        for file in [
            "ARG X\n",
            "FROM scratch AS a\nCOPY --from=a /x /y",
            "# syntax=example.com/custom\nFROM scratch",
            "FROM scratch\nARG F=\u{1b}[0m",
        ] {
            assert!(outline(file, &Options::default()).is_err(), "{file}");
        }
        for options in [
            Options {
                target: Some("missing".into()),
                ..Options::default()
            },
            Options {
                remote: Some("https://example.test/src".into()),
                ..Options::default()
            },
        ] {
            assert!(outline("FROM scratch", &options).is_err());
        }
    }
}
