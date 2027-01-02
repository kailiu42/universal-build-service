// SPDX-License-Identifier: Apache-2.0

use std::{
    collections::BTreeMap,
    ffi::OsString,
    fmt, fs,
    io::{BufRead, BufReader},
    num::NonZeroUsize,
    path::{Component, Path, PathBuf},
    str::FromStr,
};

use anyhow::{Context, Result, ensure};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    cache,
    columns::{self, Session},
    run::Settings,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, ValueEnum)]
pub(crate) enum Kind {
    Prjconf,
    Macros,
    Expand,
    Version,
    Rich,
    Spec,
    Recipe,
}

impl Kind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Prjconf => "prjconf",
            Self::Macros => "macros",
            Self::Expand => "expand",
            Self::Version => "version",
            Self::Rich => "rich",
            Self::Spec => "spec",
            Self::Recipe => "recipe",
        }
    }
}

impl FromStr for Kind {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        <Self as ValueEnum>::from_str(value, false).map_err(anyhow::Error::msg)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub(crate) enum Family {
    Curated,
    Prjconf,
    SpecFactory,
    SpecRawhide,
    SpecLeap,
    SpecOpeneuler,
    DebianDsc,
    DebianControl,
    Arch,
    Alpine,
    Versions,
    Gen,
}

impl Family {
    pub(crate) fn name(self) -> String {
        self.to_possible_value()
            .map_or_else(String::new, |value| value.get_name().to_owned())
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Shard {
    index: NonZeroUsize,
    total: NonZeroUsize,
}

impl Shard {
    pub(crate) fn is_whole(self) -> bool {
        self.total.get() == 1
    }

    fn includes(self, id: &str) -> bool {
        if self.is_whole() {
            return true;
        }
        let digest = Sha256::digest(id.as_bytes());
        let word = u64::from_be_bytes(std::array::from_fn(|index| digest[index]));
        word % self.total.get() as u64 + 1 == self.index.get() as u64
    }
}

impl fmt::Display for Shard {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}/{}", self.index, self.total)
    }
}

impl FromStr for Shard {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        let (index, total) = value.split_once('/').context("shard must use i/n")?;
        let index = index.parse::<NonZeroUsize>()?;
        let total = total.parse::<NonZeroUsize>()?;
        ensure!(index <= total, "shard index must not exceed its count");
        Ok(Self { index, total })
    }
}

pub(crate) enum Selection {
    Family(Family),
    Case(Kind, PathBuf),
}

#[derive(Deserialize, Serialize)]
struct Manifest {
    arches: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    configs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    recipes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    input: Option<String>,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

pub(crate) struct Request {
    pub(crate) id: String,
    pub(crate) kind: Kind,
    pub(crate) profiles: Vec<String>,
    pub(crate) config_id: Option<String>,
    pub(crate) limit: bool,
    pub(crate) auxiliary: bool,
    pub(crate) expected: Option<Value>,
    pub(crate) wire: Value,
    pub(crate) directory: Option<PathBuf>,
    pub(crate) split_ids: Vec<String>,
}

#[derive(Default)]
pub(crate) struct Inputs {
    pub(crate) rows: Vec<Request>,
    pub(crate) config_sets: BTreeMap<String, Value>,
}

impl Inputs {
    fn spec(
        &mut self,
        mut wire: Value,
        configs: Value,
        auxiliary_root: &Path,
        limit: bool,
        expected: Option<Value>,
    ) -> Result<()> {
        let id = wire["id"]
            .as_str()
            .context("spec request has no id")?
            .to_owned();
        let profiles = wire
            .get("profiles")
            .cloned()
            .map_or_else(|| Ok(vec!["default".to_owned()]), serde_json::from_value)?;
        let arches: Vec<String> = serde_json::from_value(wire["arches"].clone())?;
        let config_id = format!("config-{}", cache::key("config", &(&arches, &configs))?);
        let object = wire
            .as_object_mut()
            .context("expected object spec request")?;
        object.remove("configs");
        object.insert("config_set".to_owned(), json!(&config_id));
        if !self.config_sets.contains_key(&config_id) {
            let directory = auxiliary_root.join(&config_id);
            fs::create_dir_all(&directory)?;
            let configs = configs.as_array().context("expected spec config layers")?;
            // Keep even a single config as a layer: prjconf takes a different
            // path for an unlayered file. Combining a trailing empty input
            // yields exactly the configuration stack used by spec.
            fs::write(directory.join("input.conf"), b"")?;
            let mut paths = Vec::with_capacity(configs.len());
            for (index, layer) in configs.iter().enumerate() {
                let name = format!("layer-{index}.conf");
                fs::write(
                    directory.join(&name),
                    decode(layer.as_str().context("config layer must be base64 text")?)?,
                )?;
                paths.push(name);
            }
            let manifest = Manifest {
                arches,
                configs: paths,
                recipes: Vec::new(),
                input: None,
                extra: BTreeMap::new(),
            };
            fs::write(directory.join("case.toml"), toml::to_string(&manifest)?)?;
            self.rows.push(Request {
                wire: json!({
                    "id": &config_id, "kind": "prjconf", "arches": manifest.arches,
                    "input": "", "configs": configs
                }),
                id: config_id.clone(),
                kind: Kind::Prjconf,
                profiles: Vec::new(),
                config_id: None,
                limit: false,
                auxiliary: true,
                expected: None,
                directory: Some(directory),
                split_ids: Vec::new(),
            });
            self.config_sets.insert(
                config_id.clone(),
                json!({"config_set": &config_id, "configs": configs}),
            );
        }
        self.rows.push(Request {
            id,
            kind: Kind::Spec,
            profiles,
            config_id: Some(config_id),
            limit,
            auxiliary: false,
            expected,
            wire,
            directory: None,
            split_ids: Vec::new(),
        });
        Ok(())
    }

    fn directory(
        &mut self,
        kind: Kind,
        directory: PathBuf,
        curated_id: Option<&str>,
        limit: bool,
        sid: &Session,
        shard: Shard,
    ) -> Result<()> {
        let id = curated_id.unwrap_or(case_name(&directory)?).to_owned();
        let path = directory.join("case.toml");
        let mut manifest: Manifest = toml::from_str(
            &fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?,
        )
        .with_context(|| format!("parse {}", path.display()))?;
        ensure!(!manifest.arches.is_empty(), "{id}: no architectures");
        let mut split_ids: Vec<String> = Vec::new();
        let mut directory = directory;
        if kind == Kind::Recipe && !manifest.recipes.is_empty() {
            split_ids = cache::read(&directory.join("recipe-ids.json"))?.unwrap_or_else(|| {
                manifest
                    .recipes
                    .iter()
                    .map(|name| format!("{id}/{name}"))
                    .collect()
            });
            ensure!(
                split_ids.len() == manifest.recipes.len(),
                "{id}: recipe ids and paths have different lengths"
            );
            if !shard.is_whole() {
                let pairs = split_ids
                    .into_iter()
                    .zip(manifest.recipes)
                    .filter(|(id, _)| shard.includes(id));
                (split_ids, manifest.recipes) = pairs.unzip();
                if split_ids.is_empty() {
                    return Ok(());
                }
                let filtered = sid.dir.join("selected").join(&id);
                fs::create_dir_all(&filtered)?;
                for name in manifest.recipes.iter().chain(&manifest.configs) {
                    let src = input_file(&directory, name)?;
                    let dest = filtered.join(name);
                    if let Some(parent) = dest.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    if fs::hard_link(&src, &dest).is_err() {
                        fs::copy(src, dest)?;
                    }
                }
                fs::write(filtered.join("case.toml"), toml::to_string(&manifest)?)?;
                directory = filtered;
            }
        } else if !shard.includes(&id) {
            return Ok(());
        }
        let expected = cache::read::<Value>(&directory.join("expected.json"))?
            .and_then(|mut expected| expected.as_object_mut()?.remove("result"));
        let (mut wire, configs) = encode_case(kind, &directory, manifest)
            .with_context(|| format!("encode {}", directory.display()))?;
        wire["id"] = json!(&id);
        if kind == Kind::Spec {
            return self.spec(wire, configs, &sid.dir.join("configs"), limit, expected);
        }
        wire["kind"] = json!(kind.name());
        wire["configs"] = configs;
        self.rows.push(Request {
            id,
            kind,
            profiles: Vec::new(),
            config_id: None,
            limit,
            auxiliary: false,
            expected,
            wire,
            directory: Some(directory),
            split_ids,
        });
        Ok(())
    }
}

fn case_name(directory: &Path) -> Result<&str> {
    directory
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .with_context(|| format!("invalid case directory {}", directory.display()))
}

fn input_file(directory: &Path, name: &str) -> Result<PathBuf> {
    ensure!(
        !name.contains(['\\', '\0'])
            && name.split('/').all(|part| !matches!(part, "" | "." | ".."))
            && Path::new(name)
                .components()
                .all(|part| matches!(part, Component::Normal(_))),
        "invalid case-relative path {name:?}"
    );
    let path = directory.join(name).canonicalize()?;
    ensure!(
        path.starts_with(directory),
        "input escapes case directory: {name:?}"
    );
    Ok(path)
}

fn encode_case(kind: Kind, directory: &Path, manifest: Manifest) -> Result<(Value, Value)> {
    let read =
        |name: &str| -> Result<String> { Ok(encode(&fs::read(input_file(directory, name)?)?)) };
    let configs = manifest
        .configs
        .iter()
        .map(|name| read(name))
        .collect::<Result<Vec<_>>>()?;
    let mut fields = Value::Object(manifest.extra.into_iter().collect());
    fields["arches"] = json!(manifest.arches);
    if kind == Kind::Recipe && !manifest.recipes.is_empty() {
        let contents = manifest
            .recipes
            .iter()
            .map(|name| read(name))
            .collect::<Result<Vec<_>>>()?;
        fields["recipe_paths"] = json!(manifest.recipes);
        fields["inputs"] = json!(contents);
    } else {
        let name = match kind {
            Kind::Prjconf => "input.conf",
            Kind::Macros => "input.macros",
            Kind::Expand => "input.repo",
            Kind::Rich => "input.txt",
            Kind::Version if directory.join("input.versions").is_file() => "input.versions",
            Kind::Version => "input.txt",
            Kind::Spec => manifest.input.as_deref().unwrap_or("input.spec"),
            Kind::Recipe => manifest.input.as_deref().context("missing recipe input")?,
        };
        fields["input"] = json!(read(name)?);
        match kind {
            Kind::Recipe => fields["recipe_path"] = json!(name),
            Kind::Version => fields["binary_versions"] = json!(name == "input.versions"),
            Kind::Expand if fields.get("requests").is_none() => fields["requests"] = json!([]),
            Kind::Spec => {
                let mut includes = BTreeMap::new();
                if let Some(entries) = fields.get("includes") {
                    for (name, file) in entries.as_object().context("expected include table")? {
                        ensure!(
                            !name.contains(['/', '\0'])
                                && !matches!(name.as_str(), "" | "." | ".."),
                            "invalid include filename {name:?}"
                        );
                        includes.insert(
                            name.clone(),
                            read(file.as_str().context("expected include path")?)?,
                        );
                    }
                }
                fields["includes"] = json!(includes);
            }
            _ => {}
        }
    }
    Ok((fields, json!(configs)))
}

fn cases(root: &Path) -> Result<Vec<PathBuf>> {
    let mut dirs = Vec::new();
    for entry in fs::read_dir(root).with_context(|| format!("read {}", root.display()))? {
        let path = entry?.path();
        if path.join("case.toml").is_file() {
            dirs.push(path);
        }
    }
    dirs.sort_unstable();
    Ok(dirs)
}

fn curated(root: &Path) -> Result<Vec<(Kind, PathBuf, bool)>> {
    let mut paths = Vec::new();
    for (name, kinds) in [
        (
            "golden",
            &[
                "prjconf", "macros", "expand", "version", "rich", "spec", "recipe",
            ][..],
        ),
        (
            "real-corpus",
            &[
                "prjconf",
                "spec",
                "debian-dsc",
                "debian-control",
                "arch",
                "alpine",
            ][..],
        ),
        ("limits", &["macros", "expand", "spec", "recipe"][..]),
    ] {
        for &directory in kinds {
            let kind = match directory {
                "debian-dsc" | "debian-control" | "arch" | "alpine" => Kind::Recipe,
                other => other.parse()?,
            };
            for path in cases(&root.join(name).join(directory))? {
                paths.push((kind, path, name == "limits"));
            }
        }
    }
    Ok(paths)
}

fn push_limit(args: &mut Vec<OsString>, limit: Option<NonZeroUsize>) {
    if let Some(limit) = limit {
        args.extend([OsString::from("--limit"), OsString::from(limit.to_string())]);
    }
}

fn load_lines(path: &Path) -> Result<impl Iterator<Item = Result<String>>> {
    Ok(BufReader::new(fs::File::open(path)?)
        .lines()
        .map(|line| line.map_err(Into::into)))
}

pub(crate) fn prepare(settings: &Settings<'_>, session: &Session) -> Result<(String, Inputs)> {
    let mut inputs = Inputs::default();
    let whole = Shard {
        index: NonZeroUsize::MIN,
        total: NonZeroUsize::MIN,
    };
    let family = match &settings.selection {
        Selection::Case(kind, path) => {
            let relative = path
                .strip_prefix(settings.repo.join("testdata/recipe"))
                .ok();
            let id = relative.and_then(Path::to_str);
            let under_limits = relative.is_some_and(|path| path.starts_with("limits"));
            inputs.directory(*kind, path.clone(), id, under_limits, session, whole)?;
            return Ok(("case".to_owned(), inputs));
        }
        Selection::Family(family) => *family,
    };
    let corpus = settings.repo.join("tools/recipe-corpus");
    let snapshots = settings.repo.join("target/recipe-corpus");
    let name = family.name();
    let list = session.dir.join("requests");
    let log = settings.out.join("prepare.log");
    match family {
        Family::Curated => {
            let mut count = 0;
            let root = settings.repo.join("testdata/recipe");
            for (kind, path, limit) in curated(&root)? {
                let id = path
                    .strip_prefix(&root)?
                    .to_str()
                    .context("non-UTF-8 curated case path")?
                    .to_owned();
                if settings.shard.includes(&id) {
                    inputs.directory(kind, path, Some(&id), limit, session, whole)?;
                    count += 1;
                    if settings.limit.is_some_and(|max| max.get() == count) {
                        break;
                    }
                }
            }
        }
        Family::Gen => {
            let dest = session.dir.join("generated");
            session.generate(
                settings.limit.map_or(2000, NonZeroUsize::get),
                settings.seed,
                &dest,
            )?;
            for entry in fs::read_dir(dest)? {
                let path = entry?.path();
                let kind = case_name(&path)?.parse()?;
                for dir in cases(&path)? {
                    inputs.directory(kind, dir, None, false, session, settings.shard)?;
                }
            }
        }
        Family::Prjconf => {
            columns::prepare(
                &corpus.join("fetch.py"),
                [
                    "--kind".into(),
                    "prjconf".into(),
                    "--out".into(),
                    snapshots.into_os_string(),
                    "--shard".into(),
                    settings.shard.to_string().into(),
                ],
                &list,
                &log,
            )?;
            let max = settings.limit.map_or(usize::MAX, NonZeroUsize::get);
            for line in load_lines(&list)?.take(max) {
                inputs.directory(
                    Kind::Prjconf,
                    PathBuf::from(line?).canonicalize()?,
                    None,
                    false,
                    session,
                    whole,
                )?;
            }
        }
        Family::SpecFactory | Family::SpecRawhide | Family::SpecLeap | Family::SpecOpeneuler => {
            let sets_path = session.dir.join("config-sets.ndjson");
            let mut args: Vec<OsString> = vec![
                "--kind".into(),
                "spec".into(),
                "--family".into(),
                name.clone().into(),
                "--out".into(),
                snapshots.into_os_string(),
                "--shard".into(),
                settings.shard.to_string().into(),
                "--jobs".into(),
                settings.jobs.get().min(4).to_string().into(),
                "--config-sets".into(),
                sets_path.clone().into_os_string(),
                "--lock".into(),
                settings.out.join("spec-lock.json").into_os_string(),
            ];
            push_limit(&mut args, settings.limit);
            columns::prepare(&corpus.join("fetch.py"), args, &list, &log)?;
            let mut sets = BTreeMap::new();
            for line in load_lines(&sets_path)? {
                let mut declaration: Value = serde_json::from_str(&line?)?;
                let key = declaration["config_set"]
                    .as_str()
                    .context("missing config set name")?
                    .to_owned();
                let layers = declaration
                    .get_mut("configs")
                    .context("missing config set layers")?
                    .take();
                ensure!(
                    sets.insert(key, layers).is_none(),
                    "duplicate spec config set"
                );
            }
            for line in load_lines(&list)? {
                let mut wire: Value = serde_json::from_str(&line?)?;
                let configs = if let Some(layers) = wire.get_mut("configs") {
                    layers.take()
                } else {
                    let key = wire["config_set"]
                        .as_str()
                        .context("missing spec config set")?;
                    sets.get(key)
                        .with_context(|| format!("unknown config set {key:?}"))?
                        .clone()
                };
                inputs.spec(wire, configs, &session.dir.join("configs"), false, None)?;
            }
        }
        Family::DebianDsc
        | Family::DebianControl
        | Family::Arch
        | Family::Alpine
        | Family::Versions => {
            let mut args = vec![
                "prepare".into(),
                name.clone().into(),
                settings
                    .repo
                    .join("target/recipe-corpus-cache")
                    .into_os_string(),
                session.dir.clone().into_os_string(),
                session.legacy().as_os_str().to_owned(),
            ];
            push_limit(&mut args, settings.limit);
            columns::prepare(&corpus.join("recipes"), args, &list, &log)?;
            for line in load_lines(&list)? {
                let line = line?;
                let (kind, path) = line
                    .split_once('\t')
                    .context("expected corpus kind and case directory")?;
                inputs.directory(
                    kind.parse()?,
                    PathBuf::from(path).canonicalize()?,
                    None,
                    false,
                    session,
                    settings.shard,
                )?;
            }
        }
    }
    ensure!(
        !inputs.rows.is_empty(),
        "{name}: no cases in shard {}",
        settings.shard
    );
    inputs.rows.sort_unstable_by(|left, right| {
        (left.kind.name(), &left.id).cmp(&(right.kind.name(), &right.id))
    });
    Ok((name, inputs))
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let a = chunk[0] as usize;
        let b = chunk.get(1).copied().unwrap_or_default() as usize;
        let c = chunk.get(2).copied().unwrap_or_default() as usize;
        out.push(BASE64[a >> 2] as char);
        out.push(BASE64[((a & 3) << 4) | (b >> 4)] as char);
        out.push(if chunk.len() > 1 {
            BASE64[((b & 15) << 2) | (c >> 6)] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            BASE64[c & 63] as char
        } else {
            '='
        });
    }
    out
}

fn decode(text: &str) -> Result<Vec<u8>> {
    let (groups, remainder) = text.as_bytes().as_chunks::<4>();
    ensure!(remainder.is_empty(), "invalid base64 length");
    let mut out = Vec::with_capacity(groups.len() * 3);
    let base = |character| {
        BASE64
            .iter()
            .position(|&byte| byte == character)
            .map(|n| n as u8)
            .context("invalid base64 character")
    };
    let group_count = groups.len();
    for (index, group) in groups.iter().enumerate() {
        let a = base(group[0])?;
        let b = base(group[1])?;
        out.push((a << 2) | (b >> 4));
        if group[2] == b'=' {
            ensure!(
                group[3] == b'=' && b & 15 == 0 && index + 1 == group_count,
                "invalid base64 padding"
            );
        } else {
            let c = base(group[2])?;
            out.push((b << 4) | (c >> 2));
            if group[3] == b'=' {
                ensure!(
                    c & 3 == 0 && index + 1 == group_count,
                    "invalid base64 padding"
                );
            } else {
                out.push((c << 6) | base(group[3])?);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn encoded_non_utf8_and_padding() -> anyhow::Result<()> {
        let bytes = [0xff, 0x80, 0x00, 0x0a];
        assert_eq!(super::encode(&bytes), "/4AACg==");
        assert_eq!(super::decode("/4AACg==")?, bytes);
        assert!(super::decode("/4AACx==").is_err());
        assert!(super::decode("Cg==AAAA").is_err());
        Ok(())
    }
}
