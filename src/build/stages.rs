//! Stage selection for Dockerfile aliases and --no-cache-filter.
use anyhow::{ensure, Result};
use std::collections::BTreeSet;

pub(super) fn alias(name: &str) -> Result<String> {
    let name = name.to_ascii_lowercase();
    ensure!(
        name.starts_with(|c: char| c.is_ascii_lowercase())
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b)),
        "invalid stage name {name:?}"
    );
    Ok(name)
}

#[derive(Debug, Default)]
pub(crate) struct StageFilter(BTreeSet<String>);

impl StageFilter {
    pub(crate) fn add(&mut self, names: &str) -> Result<()> {
        for name in names.split(',') {
            self.0.insert(alias(name)?);
        }
        Ok(())
    }

    pub(crate) fn check(&self, all: bool) -> Result<()> {
        ensure!(
            !all || self.0.is_empty(),
            "--no-cache and --no-cache-filter cannot be used together"
        );
        Ok(())
    }

    /// Dockerfile aliases are already lowercase. Generated progress labels
    /// for unnamed stages and additional contexts must never match a filter.
    pub(crate) fn matches(&self, stage: Option<&str>) -> bool {
        stage.is_some_and(|name| self.0.contains(name))
    }

    /// BuildKit treats an empty no-cache attribute as "disable all caching".
    /// Omit the option entirely when the user did not select any stages.
    pub(crate) fn names(&self) -> Option<String> {
        (!self.0.is_empty()).then(|| {
            self.0
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(",")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_selection_is_independent_of_order_and_case() {
        let mut filter = StageFilter::default();
        assert_eq!(filter.names(), None);
        filter.check(true).unwrap();
        filter.add("Verify_1,Package.bin").unwrap();
        filter.add("verify_1,test-x").unwrap();
        assert_eq!(
            filter.names().as_deref(),
            Some("package.bin,test-x,verify_1")
        );
        assert!(filter.matches(Some("verify_1")));
        assert!(!filter.matches(Some("verify")));
        assert!(!filter.matches(None));
        assert!(filter.check(true).is_err());
        filter.check(false).unwrap();
    }

    #[test]
    fn empty_and_invalid_filters_do_not_turn_into_other_options() {
        for names in [
            "", "a,", ",a", "a,,b", "a b", "--pull", "foo=bar", "0", "a/b",
        ] {
            assert!(StageFilter::default().add(names).is_err(), "{names:?}");
        }
    }
}
