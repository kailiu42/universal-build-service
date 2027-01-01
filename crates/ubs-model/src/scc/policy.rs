use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::types::{MultibuildName, ProjectName, Prpa};

/// Project policy revision. Zero denotes a project that has never set policy.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct PolicyRevision(pub i64);

/// How the scheduler treats cyclic feedback in supported builds.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PolicyMode {
    /// Preserve the existing scheduler behavior.
    #[default]
    Legacy,
    /// Record what the new policy would do without changing scheduling.
    Observe,
    /// Enforce the configured wave limit.
    Bounded,
}

/// Disposition of an unstable candidate when the wave budget runs out.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum OnLimit {
    /// Freeze feedback and retain the private candidate for diagnosis.
    #[default]
    Held,
    /// Freeze feedback and release candidate references.
    Discard,
}

/// A wave budget, including the first wave, in the inclusive range `1..=16`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct WaveLimit(u8);

impl WaveLimit {
    /// The numeric wave budget, including the first wave.
    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }
}

impl Default for WaveLimit {
    fn default() -> Self {
        Self(2)
    }
}

impl TryFrom<u8> for WaveLimit {
    type Error = PolicyError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        if (1..=16).contains(&value) {
            Ok(Self(value))
        } else {
            Err(PolicyError::WaveRange)
        }
    }
}

impl From<WaveLimit> for u8 {
    fn from(limit: WaveLimit) -> Self {
        limit.get()
    }
}

/// The local producer required to replace a bootstrap input in a target.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PolicySelector {
    /// The target in which this producer must replace the bootstrap input.
    pub target: Prpa,
    /// The concrete member that must supply local output.
    pub producer: MultibuildName,
}

/// Explicit project settings. Omission inherits the default; an empty list is
/// an explicit setting distinct from omission.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyOptions {
    /// Scheduler mode override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<PolicyMode>,
    /// Wave budget override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_waves: Option<WaveLimit>,
    /// Candidate disposition override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_limit: Option<OnLimit>,
    /// Producers whose bootstrap outputs need to be replaced locally.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_local_producers: Option<BTreeSet<PolicySelector>>,
}

/// Project policy with defaults filled in.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct EffectivePolicy {
    /// Scheduler mode.
    pub mode: PolicyMode,
    /// Wave budget including the initial wave.
    pub max_waves: WaveLimit,
    /// Candidate disposition at the wave limit.
    pub on_limit: OnLimit,
    /// Producers whose bootstrap outputs need to be replaced locally.
    pub required_local_producers: BTreeSet<PolicySelector>,
}

/// Invalid SCC policy or selector.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum PolicyError {
    /// The wave limit is outside the supported range.
    #[error("max_waves must be between 1 and 16")]
    WaveRange,
    /// A selector names a target in another project.
    #[error("SCC policy selectors must name targets in the configured project")]
    ForeignProject,
    /// A seed does not name a concrete build member in a concrete target.
    #[error("SCC policy selectors must name an exact repository, architecture, and build member")]
    InexactSelector,
}

impl PolicyOptions {
    /// Returns this configuration with defaults filled in.
    #[must_use]
    pub fn effective(&self) -> EffectivePolicy {
        EffectivePolicy {
            mode: self.mode.unwrap_or_default(),
            max_waves: self.max_waves.unwrap_or_default(),
            on_limit: self.on_limit.unwrap_or_default(),
            required_local_producers: self.required_local_producers.clone().unwrap_or_default(),
        }
    }

    /// Iterates over the targets named by the explicit selectors.
    pub fn targets(&self) -> impl Iterator<Item = &Prpa> {
        self.required_local_producers
            .iter()
            .flatten()
            .map(|producer| &producer.target)
    }

    /// Validates seed selectors without consulting a repository.
    ///
    /// # Errors
    ///
    /// Rejects foreign or inexact selectors.
    pub fn validate(&self, project: &ProjectName) -> Result<(), PolicyError> {
        for selector in self.required_local_producers.iter().flatten() {
            let target = &selector.target;
            if target.project() != project {
                return Err(PolicyError::ForeignProject);
            }
            if target.repository().as_str().contains(['*', '?', '[', ']'])
                || selector.producer.as_str().starts_with('_')
            {
                return Err(PolicyError::InexactSelector);
            }
        }
        Ok(())
    }
}
