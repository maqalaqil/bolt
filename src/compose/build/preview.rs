//! Render the resolved Compose builds as a Bake plan without preparing a build.
use super::{local_cache, Build, Builds, Notes, Ready, Secret, Service};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

fn target_name(service: &str) -> String {
    service.replace('.', "_")
}

impl Builds {
    pub(in crate::compose) fn preview(
        &self,
        project: &str,
        services: &BTreeMap<String, Service>,
        selected: &[String],
    ) -> Result<Option<Value>> {
        let mut names: BTreeSet<_> = services
            .keys()
            .filter(|name| selected.is_empty() || selected.contains(name))
            .filter(|name| self.0.contains_key(*name))
            .collect();
        if names.is_empty() {
            return Ok(None);
        }
        // Validate exactly the chosen builds and their transitive contexts.
        // Execution deduplicates by image, but Bake needs every service alias.
        let notes = Notes::default();
        for ready in self.order(names.iter().copied())? {
            names.extend(&ready.needs);
            for note in &ready.notes {
                notes.add(note.clone());
            }
        }
        let mut targets = BTreeMap::new();
        for name in names {
            let key = target_name(name);
            ensure!(!targets.contains_key(&key), "duplicate Bake target {key}");
            let build = services[name]
                .build
                .as_ref()
                .context("missing service build")?;
            let target = build
                .target_json(project, name, self.ready(name)?)
                .with_context(|| format!("service {name}"))?;
            targets.insert(key, target);
        }
        notes.print();
        let group: Vec<_> = targets.keys().collect();
        Ok(Some(
            json!({"group":{"default":{"targets":group}}, "target":targets}),
        ))
    }
}

impl Build {
    fn target_json(&self, project: &str, name: &str, ready: &Ready) -> Result<Value> {
        let mut labels = self.labels.clone();
        labels.insert("com.docker.compose.project".into(), project.into());
        labels.insert("com.docker.compose.service".into(), name.into());
        labels.insert(
            "com.docker.compose.version".into(),
            env!("CARGO_PKG_VERSION").into(),
        );
        let mut tags = self.tags.clone();
        tags.push(ready.image.clone());
        let mut contexts = self.additional_contexts.clone();
        for source in contexts.values_mut() {
            if let Some(peer) = source.strip_prefix("service:") {
                *source = format!("target:{}", target_name(peer));
            }
        }
        let mut hosts = BTreeMap::<_, String>::new();
        for host in &self.extra_hosts {
            let (key, addr) = host.split_once('=').context("expected HOST=ADDRESS")?;
            let addresses = hosts.entry(key).or_default();
            if !addresses.is_empty() {
                addresses.push(',');
            }
            addresses.push_str(addr);
        }
        let secrets = ready
            .secrets
            .iter()
            .map(|(id, secret)| secret.reference(id))
            .collect::<Result<Vec<_>>>()?;
        let dockerfile = self.dockerfile.as_ref().map(|file| {
            let context = Path::new(&self.context);
            if context.is_absolute() {
                context.join(file)
            } else {
                file.into()
            }
        });
        let cache_from: Vec<_> = self
            .cache_from
            .iter()
            .filter(|cache| local_cache(cache))
            .collect();
        let stages = self
            .stage_filter()?
            .map(|list| list.split(',').map(str::to_owned).collect::<Vec<_>>());
        let mut target = json!({
            "context": self.context, "contexts": contexts, "dockerfile": dockerfile,
            "dockerfile-inline": self.dockerfile_inline, "args": self.args,
            "labels": labels, "tags": tags, "target": self.target,
            "platforms": self.platforms, "network": self.network, "extra-hosts": hosts,
            "cache-from": cache_from, "cache-to": self.cache_to,
            "pull": self.pull, "no-cache": self.no_cache, "no-cache-filter": stages,
            "secret": secrets, "ssh": self.ssh, "output": ["type=docker"]
        });
        // Bake distinguishes absent settings from explicit overrides.
        if let Value::Object(fields) = &mut target {
            fields.retain(|_, value| match value {
                Value::Null | Value::Bool(false) => false,
                Value::Object(map) => !map.is_empty(),
                Value::Array(items) => !items.is_empty(),
                _ => true,
            });
        }
        Ok(target)
    }
}

impl Secret {
    /// A Bake descriptor references the source. Never call Secret::read or
    /// place an inline secret value in the JSON or an error.
    fn reference(&self, id: &str) -> Result<String> {
        ensure!(
            self.content.is_none(),
            "cannot preview inline build secrets"
        );
        let (kind, source) = match &self.environment {
            Some(name) => ("type=env,env", name.as_str()),
            None => (
                "type=file,src",
                self.file
                    .as_ref()
                    .and_then(|file| file.to_str())
                    .context("missing secret path")?,
            ),
        };
        // Bake parses descriptors as CSV. Reject ambiguous fields instead
        // of allowing a path or name to introduce another option.
        for field in [id, source] {
            ensure!(
                !field.is_empty() && !field.contains([',', '"', '\r', '\n']),
                "invalid Bake secret reference"
            );
        }
        Ok(format!("id={id},{kind}={source}"))
    }
}
