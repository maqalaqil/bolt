//! Read the files of one project and follow `include` and `extends`.
use super::{
    document::{self, Layer},
    dotenv::{self, Variables},
    load::{entries, fill, resolve_paths, text},
    merge::{clear, merge, merge_service},
    schema::{self, Scope},
    template::Missing,
};
use anyhow::{bail, ensure, Context, Result};
use std::{
    cell::Cell,
    path::{Path, PathBuf},
};
use yaml_serde::{Mapping, Value};

// Includes can name the same file repeatedly at every level.
const MAX_FILES: usize = 256;

pub(super) type Opened = Vec<(PathBuf, Vec<Layer>)>;

pub(super) struct Reader<'a> {
    pub scope: &'a Scope,
    pub missing: &'a Missing,
    pub literal: bool,
    /// Whether a file asks for `service_started` in the long form.
    pub explicit_start: Cell<bool>,
    files: Cell<usize>,
}

impl<'a> Reader<'a> {
    pub fn new(scope: &'a Scope, missing: &'a Missing, literal: bool) -> Self {
        Self {
            scope,
            missing,
            literal,
            explicit_start: Cell::new(false),
            files: Cell::new(0),
        }
    }

    fn open(&self, path: &Path) -> Result<Vec<Layer>> {
        self.files.set(self.files.get() + 1);
        ensure!(
            self.files.get() <= MAX_FILES,
            "the project reads more than {MAX_FILES} files through include and extends"
        );
        document::read(path)
    }

    /// Substitute variables and write out every short form.
    fn layer(&self, value: Value, dir: &Path, variables: &Variables) -> Result<Mapping> {
        let value = if self.literal {
            value
        } else {
            document::interpolate(
                value,
                "",
                &|name| variables.get(name).cloned(),
                self.missing,
            )?
        };
        if starts_explicitly(&value) {
            self.explicit_start.set(true);
        }
        let scope = self.scope.within(dir);
        let Some(Value::Mapping(mut root)) =
            schema::normalize(&schema::PROJECT, value, "", &scope)?
        else {
            bail!("expected a mapping at the top of the Compose file");
        };
        if root.remove("version").is_some() {
            scope.warn("the version field is obsolete and has no effect".into());
        }
        if root.contains_key("services") {
            for service in entries(&mut root, "services").values_mut() {
                resolve_paths(service, &scope)?;
            }
        }
        Ok(root)
    }

    /// Merge files in order. Each one first pulls in what it refers to.
    pub fn project(
        &self,
        files: Opened,
        dir: &Path,
        variables: &Variables,
        parents: &[PathBuf],
    ) -> Result<Mapping> {
        let mut model = Mapping::new();
        for (file, layers) in files {
            ensure!(
                !parents.contains(&file),
                "include cycle through {}",
                file.display()
            );
            let parents = [parents, std::slice::from_ref(&file)].concat();
            for Layer { value, cleared } in layers {
                let mut root = self
                    .layer(value, dir, variables)
                    .with_context(|| format!("in {}", file.display()))?;
                if let Some(Value::Sequence(includes)) = root.remove("include") {
                    for include in &includes {
                        let mut base = self.include(include, variables, &parents)?;
                        cleared.iter().for_each(|path| clear(&mut base, path));
                        root = merge(base, root);
                    }
                }
                if root.contains_key("services") {
                    let services = entries(&mut root, "services");
                    let names: Vec<Value> = services.keys().cloned().collect();
                    for name in names.iter().filter_map(Value::as_str) {
                        self.extend(services, name, &cleared, &file, variables, &mut Vec::new())?;
                    }
                }
                cleared.iter().for_each(|path| clear(&mut model, path));
                model = merge(model, root);
            }
        }
        Ok(model)
    }

    /// An included project has its own directory and `.env`. Variables of the
    /// including project win.
    fn include(
        &self,
        include: &Value,
        variables: &Variables,
        parents: &[PathBuf],
    ) -> Result<Mapping> {
        let paths = |key: &str| -> Vec<PathBuf> {
            match include.get(key) {
                Some(Value::String(path)) => vec![path.into()],
                Some(Value::Sequence(items)) => items
                    .iter()
                    .filter_map(|path| path.as_str().map(PathBuf::from))
                    .collect(),
                _ => Vec::new(),
            }
        };
        let files = paths("path");
        let Some(first) = files.first() else {
            return Ok(Mapping::new());
        };
        let dir = match include.get("project_directory").and_then(Value::as_str) {
            Some(dir) => PathBuf::from(dir),
            None => first.parent().context("missing project directory")?.into(),
        };
        let env_files = paths("env_file");
        let (env_files, required) = match env_files.is_empty() {
            true => (vec![dir.join(".env")], false),
            false => (env_files, true),
        };
        let variables = with_env_files(variables, &env_files, required, self.missing)?;
        let opened = files
            .into_iter()
            .map(|path| Ok((path.clone(), self.open(&path)?)))
            .collect::<Result<_>>()
            .context("include")?;
        let mut model = self.project(opened, &dir, &variables, parents)?;
        model.remove("name");
        if model.contains_key("services") {
            for service in entries(&mut model, "services").values_mut() {
                // The including project may not know these variables.
                let lookup = |name: &str| variables.get(name).cloned();
                fill(service.get_mut("environment"), lookup);
                let args = service.get_mut("build").and_then(|b| b.get_mut("args"));
                fill(args, lookup);
            }
        }
        Ok(model)
    }

    /// Put the service that `name` extends underneath it.
    fn extend(
        &self,
        services: &mut Mapping,
        name: &str,
        cleared: &[Vec<String>],
        file: &Path,
        variables: &Variables,
        chain: &mut Vec<(PathBuf, String)>,
    ) -> Result<()> {
        let Some(service) = services.get(name).and_then(Value::as_mapping) else {
            return Ok(());
        };
        // It stays in place until it is resolved, so that a cycle finds it.
        let Some(Value::Mapping(extends)) = service.get("extends").cloned() else {
            return Ok(());
        };
        let place = (file.to_owned(), name.to_owned());
        ensure!(
            !chain.contains(&place),
            "extends cycle through service {name}"
        );
        chain.push(place);
        let target = text(&extends, "service").context("extends: missing service")?;
        let absent = |file: &Path| {
            format!(
                "service {name} extends {target}, which {} does not define",
                file.display()
            )
        };
        let mut base = match text(&extends, "file").map(PathBuf::from) {
            Some(other) => {
                let context = || format!("service {name}: extends {}", other.display());
                let dir = other.parent().context("missing directory")?;
                let mut model = Mapping::new();
                let mut marks = Vec::new();
                for Layer { value, cleared } in self.open(&other).with_context(context)? {
                    let root = self.layer(value, dir, variables).with_context(context)?;
                    cleared.iter().for_each(|path| clear(&mut model, path));
                    model = merge(model, root);
                    marks.extend(cleared);
                }
                let theirs = entries(&mut model, "services");
                // A cycle through this file must find itself by its path.
                self.extend(theirs, target, &marks, &other, variables, chain)?;
                theirs.remove(target).with_context(|| absent(&other))?
            }
            None => {
                self.extend(services, target, cleared, file, variables, chain)?;
                services
                    .get(target)
                    .cloned()
                    .with_context(|| absent(file))?
            }
        };
        chain.pop();
        let base = base.as_mapping_mut().with_context(|| absent(file))?;
        for path in cleared {
            if let [section, owner, rest @ ..] = &path[..] {
                if section == "services" && owner == name {
                    clear(base, rest);
                }
            }
        }
        if let Some(Value::Mapping(service)) = services.get_mut(name) {
            service.remove("extends");
            *service = merge_service(std::mem::take(base), std::mem::take(service));
        }
        Ok(())
    }
}

/// Add values from environment files under those already known.
pub(super) fn with_env_files(
    variables: &Variables,
    files: &[PathBuf],
    required: bool,
    missing: &Missing,
) -> Result<Variables> {
    let mut remaining = dotenv::PROJECT_BYTES;
    let mut found = Variables::new();
    for path in files {
        dotenv::load(
            path,
            required,
            false,
            &mut found,
            &mut remaining,
            &|name| variables.get(name).cloned(),
            missing,
        )?;
    }
    found.extend(variables.iter().map(|(k, v)| (k.clone(), v.clone())));
    Ok(found)
}

fn starts_explicitly(document: &Value) -> bool {
    let services = document.get("services").and_then(Value::as_mapping);
    services
        .into_iter()
        .flat_map(Mapping::values)
        .filter_map(|service| service.get("depends_on")?.as_mapping())
        .flat_map(Mapping::values)
        .any(|peer| peer.get("condition").and_then(Value::as_str) == Some("service_started"))
}
