use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Deserializer, de};

type NameMap = BTreeMap<String, String>;
type NameLists = BTreeMap<String, Vec<String>>;

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Case {
    Expand {
        name: String,
        pool: Pool,
        requests: Vec<Vec<String>>,
        #[serde(default)]
        config: Config,
    },
    Providers {
        name: String,
        pool: Pool,
        queries: Vec<String>,
    },
    SchedulingMaps {
        name: String,
        pool: Pool,
        local: String,
        #[serde(default)]
        notready: NameLists,
    },
    Sort {
        name: String,
        dependencies: NameLists,
        packages: Vec<String>,
        map: Option<NameMap>,
        sources: Option<NameMap>,
        #[serde(default)]
        mode: SortMode,
    },
    GenMeta {
        name: String,
        subpackages: Vec<String>,
        lines: Vec<String>,
        #[serde(default)]
        algo: MetaAlgorithm,
    },
    AddMeta {
        name: String,
        base: Vec<String>,
        input: MetaText,
        bin: String,
        packid: Option<String>,
    },
    DepthOfDifference {
        name: String,
        left: Vec<String>,
        right: MetaText,
    },
    Record {
        name: String,
        pool: Pool,
    },
    BuildGraph {
        name: String,
        pool: Pool,
        #[serde(default)]
        config: Config,
        binary_to_source: NameMap,
        known_binaries: Vec<String>,
        packages: Vec<GraphPackage>,
    },
}

impl Case {
    pub(super) fn identity(&self) -> (&str, &'static str) {
        match self {
            Self::Expand { name, .. } => (name, "expand"),
            Self::Providers { name, .. } => (name, "providers"),
            Self::SchedulingMaps { name, .. } => (name, "scheduling_maps"),
            Self::Sort { name, .. } => (name, "sort"),
            Self::GenMeta { name, .. } => (name, "gen_meta"),
            Self::AddMeta { name, .. } => (name, "add_meta"),
            Self::DepthOfDifference { name, .. } => (name, "depth_of_difference"),
            Self::Record { name, .. } => (name, "record"),
            Self::BuildGraph { name, .. } => (name, "build_graph"),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pool {
    #[serde(default)]
    dist: Dist,
    repositories: Vec<Repository>,
    #[serde(default)]
    unordered: bool,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Dist {
    #[default]
    Rpm,
    Deb,
    Arch,
    Apk,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Repository {
    Inline {
        name: String,
        packages: Vec<Package>,
    },
    Snapshot {
        name: String,
        #[serde(deserialize_with = "relative_path")]
        solv: PathBuf,
    },
}

fn relative_path<'de, D: Deserializer<'de>>(input: D) -> Result<PathBuf, D::Error> {
    let path = PathBuf::deserialize(input)?;
    if path.is_absolute() {
        return Err(de::Error::custom(
            "expected a relative repository snapshot path",
        ));
    }
    Ok(path)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Package {
    name: String,
    arch: String,
    version: String,
    epoch: Option<String>,
    release: Option<String>,
    source: Option<String>,
    path: Option<String>,
    id: Option<String>,
    hdrmd5: Option<String>,
    multiarch: Option<MultiArch>,
    annotation: Option<String>,
    #[serde(default)]
    provides: Vec<String>,
    #[serde(default)]
    requires: Vec<String>,
    #[serde(default)]
    conflicts: Vec<String>,
    #[serde(default)]
    obsoletes: Vec<String>,
    #[serde(default)]
    recommends: Vec<String>,
    #[serde(default)]
    suggests: Vec<String>,
    #[serde(default)]
    supplements: Vec<String>,
    #[serde(default)]
    enhances: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum MultiArch {
    No,
    Same,
    Foreign,
    Allowed,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Config {
    prefer: Vec<String>,
    ignore: Vec<String>,
    conflict: Vec<String>,
    fileprovides: NameLists,
    ignoreconflicts: bool,
    dorecommends: bool,
    dosupplements: bool,
    keepfilerequires: bool,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum SortMode {
    #[default]
    Cycles,
    Sccs,
    Both,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum MetaAlgorithm {
    #[default]
    Legacy,
    CycleAware,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum MetaText {
    Text(String),
    Array(#[serde(deserialize_with = "nonempty_text_array")] Vec<String>),
}

fn nonempty_text_array<'de, D: Deserializer<'de>>(input: D) -> Result<Vec<String>, D::Error> {
    let text = Vec::deserialize(input)?;
    if text.is_empty() {
        return Err(de::Error::invalid_length(
            0,
            &"an array containing metadata text",
        ));
    }
    Ok(text)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GraphPackage {
    name: String,
    source: String,
    subpacks: Vec<String>,
    args: Option<Vec<String>>,
    exclude: Vec<String>,
    fallback: Vec<String>,
}
