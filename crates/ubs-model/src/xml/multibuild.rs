//! Source package flavor declarations (`_multibuild`).

use serde::{Deserialize, Serialize};

/// An OBS flavor manifest, before validation against its base package name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename = "multibuild")]
pub struct Multibuild {
    /// Original optional boolean spelling for whether to build the base package.
    #[serde(rename = "@buildemptyflavor", skip_serializing_if = "Option::is_none")]
    pub build_empty: Option<String>,
    /// Flavors in declaration order, including duplicates.
    #[serde(rename = "flavor", default, skip_serializing_if = "Vec::is_empty")]
    pub flavors: Vec<String>,
    /// Legacy spelling of flavor declarations; cannot be mixed with `flavor`.
    #[serde(rename = "package", default, skip_serializing_if = "Vec::is_empty")]
    pub packages: Vec<String>,
}
