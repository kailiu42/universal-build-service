// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;

use anyhow::Result;
use serde::Serialize;
use serde_json::Value;

use crate::registry::{Field, Registry, compare, compare_generated, compare_spec};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Verdict {
    Same,
    Fixed,
    Registered,
    Regression,
}

#[derive(Clone, Copy)]
pub(crate) enum Comparison {
    Spec,
    Generated,
    Fixed,
}

/// Every column pair must be compared at the same semantic point. If a pair
/// cannot descend into a subtree, fold the other pairs' differences into it.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Pairs {
    pub(crate) obs_legacy: bool,
    pub(crate) obs_recipe: bool,
    pub(crate) legacy_recipe: bool,
}

impl Pairs {
    fn merge(&mut self, other: Self) {
        self.obs_legacy |= other.obs_legacy;
        self.obs_recipe |= other.obs_recipe;
        self.legacy_recipe |= other.legacy_recipe;
    }
}

pub(crate) fn points(
    mode: Comparison,
    obs: Option<&Value>,
    legacy: &Value,
    recipe: Option<&Value>,
) -> Result<BTreeMap<String, Pairs>> {
    let mut diffs: BTreeMap<String, Pairs> = BTreeMap::new();
    if let Some(obs) = obs {
        differences(mode, obs, legacy, |p| {
            diffs.entry(p.into()).or_default().obs_legacy = true;
        })?;
        if let Some(recipe) = recipe {
            differences(mode, obs, recipe, |p| {
                diffs.entry(p.into()).or_default().obs_recipe = true;
            })?;
        }
    }
    if let Some(recipe) = recipe {
        let mode = if matches!(mode, Comparison::Spec) {
            Comparison::Fixed
        } else {
            mode
        };
        differences(mode, legacy, recipe, |p| {
            diffs.entry(p.into()).or_default().legacy_recipe = true;
        })?;
    }
    let mut roots: BTreeMap<String, Pairs> = BTreeMap::new();
    for (pointer, pairs) in diffs {
        let mut prefix = pointer.as_str();
        let parent = loop {
            let Some((next, _)) = prefix.rsplit_once('/') else {
                break None;
            };
            if roots.contains_key(next) {
                break Some(next);
            }
            prefix = next;
        };
        if let Some(parent) = parent {
            if let Some(point) = roots.get_mut(parent) {
                point.merge(pairs);
            }
        } else {
            roots.insert(pointer, pairs);
        }
    }
    Ok(roots)
}

pub(crate) fn differences(
    mode: Comparison,
    left: &Value,
    right: &Value,
    mut add: impl FnMut(&str),
) -> Result<()> {
    if left == right {
        return Ok(());
    }
    let envelope_error = |v: &Value| {
        v.as_object()
            .is_some_and(|o| o.len() == 1 && o.get("error").is_some_and(Value::is_string))
    };
    if envelope_error(left) || envelope_error(right) {
        add("");
        return Ok(());
    }
    let mut emit = |pointer: &str, _: Option<&Value>, _: Option<&Value>| {
        add(pointer);
        Ok(())
    };
    match mode {
        Comparison::Spec => compare_spec(left, right, &mut emit),
        Comparison::Generated => compare_generated(left, right, &mut emit),
        Comparison::Fixed => compare(&mut String::new(), Some(left), Some(right), &mut emit),
    }
}

pub(crate) fn verdict(pairs: Pairs, obs_present: bool, registered: bool) -> Verdict {
    if !pairs.legacy_recipe {
        Verdict::Same
    } else if obs_present && !pairs.obs_recipe && pairs.obs_legacy {
        Verdict::Fixed
    } else if registered {
        Verdict::Registered
    } else {
        Verdict::Regression
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct Registration<'a> {
    id: &'a str,
    reason: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<crate::registry::RuleStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    issue: Option<&'a str>,
}

pub(crate) fn legacy_registration<'a>(
    registry: &'a Registry,
    family: &str,
    kind: &str,
    case: &str,
    field: &Field<'_>,
) -> Option<Registration<'a>> {
    let case_name = case.rsplit('/').next().unwrap_or(case);
    if family == "gen" {
        let target = if kind == "recipe" {
            case_name
                .rsplit_once('-')
                .map_or(kind, |(target, _)| target)
        } else {
            kind
        };
        return registry.classify(target, field).map(|rule| Registration {
            id: &rule.id,
            reason: &rule.reason,
            status: Some(rule.status),
            issue: rule.issue.as_deref(),
        });
    }
    if (family == "curated"
        || (family == "case"
            && ["golden/", "real-corpus/", "limits/"]
                .iter()
                .any(|p| case.starts_with(p))))
        && let Some(entry) = registry.difference.iter().find(|entry| {
            entry.kind == kind
                && entry.selector.case == case_name
                && entry.selector.field == field.pointer
                && entry.selector.matches(field.perl, field.rust)
        })
    {
        return Some(Registration {
            id: &entry.id,
            reason: &entry.reason,
            status: None,
            issue: None,
        });
    }
    registry
        .pattern
        .iter()
        .find(|r| r.matches(family, case, field))
        .map(|rule| Registration {
            id: &rule.id,
            reason: &rule.reason,
            status: Some(rule.status),
            issue: Some(&rule.issue),
        })
}

pub(crate) fn recipe_registration<'a>(
    registry: &'a Registry,
    family: &str,
    case: &str,
    pointer: &str,
    legacy: Option<&Value>,
    recipe: Option<&Value>,
) -> Option<Registration<'a>> {
    registry
        .recipe
        .iter()
        .find(|r| r.matches(family, case, pointer, legacy, recipe))
        .map(|rule| Registration {
            id: &rule.id,
            reason: &rule.reason,
            status: None,
            issue: None,
        })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn classifies_same_fixed_regression_registered_and_missing_obs() -> Result<()> {
        let obs = json!({"same": 0, "fixed": 0, "broken": 0});
        let legacy = json!({"same": 1, "fixed": 1, "broken": 0});
        let recipe = json!({"same": 1, "fixed": 0, "broken": 2});
        let p = points(Comparison::Fixed, Some(&obs), &legacy, Some(&recipe))?;
        assert_eq!(verdict(p["/same"], true, false), Verdict::Same);
        assert_eq!(verdict(p["/fixed"], true, false), Verdict::Fixed);
        assert_eq!(verdict(p["/broken"], true, false), Verdict::Regression);
        assert_eq!(verdict(p["/broken"], true, true), Verdict::Registered);
        let p = points(Comparison::Fixed, None, &legacy, Some(&recipe))?;
        assert_eq!(verdict(p["/fixed"], false, false), Verdict::Regression);
        assert!(points(Comparison::Fixed, None, &legacy, None)?.is_empty());
        Ok(())
    }

    #[test]
    fn a_missing_subtree_is_one_regression_not_a_fix_and_a_regression() -> Result<()> {
        let obs = json!({"root": {"tag": 1}});
        let legacy = json!({});
        let recipe = json!({"root": {"tag": 2}});
        let p = points(Comparison::Fixed, Some(&obs), &legacy, Some(&recipe))?;
        assert_eq!(p.len(), 1);
        assert_eq!(verdict(p["/root"], true, false), Verdict::Regression);
        Ok(())
    }

    #[test]
    fn a_spec_resource_error_compares_at_the_document_root() -> Result<()> {
        let obs = json!({"noarch":{"default":{"result":{"deps":[]},"warnings":[]}}});
        let old = json!({"error":"spec parsing resource limit exceeded"});
        let p = points(Comparison::Spec, Some(&obs), &old, Some(&old))?;
        assert_eq!(p.len(), 1);
        assert!(p[""].obs_legacy);
        assert_eq!(verdict(p[""], true, false), Verdict::Same);
        Ok(())
    }

    #[test]
    fn registry_patterns_are_exact_and_do_not_leak_into_other_families() -> Result<()> {
        let registry: Registry = toml::from_str(
            r#"
difference = []
[[pattern]]
id = "leap-value"
family = "spec-leap"
case = "pkg"
field = "/*/default/name"
status = "tracked"
issue = "UBS-868"
reason = "fixture"
legacy_json = "[1, 2]"
[[recipe]]
id = "limit-test"
family = "curated"
case = "limits/spec/recursive"
field = ""
reason = "lower work budget"
recipe_json = '{"error":"ResourceLimit"}'
"#,
        )?;
        registry.validate()?;
        let doc = json!({});
        let value = json!([1, 2]);
        let field = Field {
            pointer: "/aarch64/default/name",
            perl: None,
            rust: Some(&value),
            perl_document: &doc,
            rust_document: &doc,
        };
        assert!(legacy_registration(&registry, "spec-leap", "spec", "pkg", &field).is_some());
        assert!(legacy_registration(&registry, "spec-leap", "spec", "other", &field).is_none());
        assert!(legacy_registration(&registry, "spec-factory", "spec", "pkg", &field).is_none());
        let changed = json!([1, 3]);
        let field = Field {
            rust: Some(&changed),
            ..field
        };
        assert!(legacy_registration(&registry, "spec-leap", "spec", "pkg", &field).is_none());
        assert!(
            recipe_registration(
                &registry,
                "curated",
                "limits/spec/recursive",
                "",
                None,
                Some(&json!({"error":"ResourceLimit"}))
            )
            .is_some()
        );
        Ok(())
    }
}
