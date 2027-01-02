// SPDX-License-Identifier: Apache-2.0

//! Project the UBS model into the temporary black-box comparison format.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Map, Value, json};

type Bytes = Vec<u8>;
type Object = Map<String, Value>;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Info {
    name: Option<Bytes>,
    epoch: Option<Bytes>,
    version: Option<Bytes>,
    release: Option<Bytes>,
    disttag: Option<Bytes>,
    url: Option<Bytes>,
    summary: Option<Bytes>,
    description: Option<Bytes>,
    build_target: Option<Bytes>,
    build_count_sync_tag: Option<Bytes>,
    dependencies: Vec<Bytes>,
    prerequisites: Vec<Bytes>,
    subpackages: Vec<Option<Bytes>>,
    exclusive_arch: Option<Vec<Bytes>>,
    excluded_arch: Option<Vec<Bytes>>,
    only_native: Vec<Bytes>,
    also_native: Vec<Bytes>,
    build_constraints: Vec<Bytes>,
    move_assets: Vec<Bytes>,
    dir_assets: Vec<Bytes>,
    config_dependent: bool,
    multiversion: bool,
    native_build: bool,
    no_use_for_build: bool,
    sources: Vec<(Bytes, Bytes)>,
    patches: Vec<(Bytes, Bytes)>,
    urls: BTreeMap<u32, Bytes>,
    icons: BTreeMap<u32, Vec<Bytes>>,
    source_lists: Vec<(Bytes, Vec<Bytes>)>,
    remote_assets: Vec<Asset>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Asset {
    url: Option<Bytes>,
    digest: Option<Bytes>,
    file: Option<Bytes>,
    final_file: Option<Bytes>,
}

impl Info {
    fn canonical(self, spec: bool) -> Result<(Object, Option<Bytes>)> {
        let mut out = Object::new();
        for (key, value) in [
            ("name", self.name),
            ("version", self.version),
            ("release", self.release),
        ] {
            if let Some(value) = value {
                out.insert(key.into(), json!(value));
            }
        }
        out.insert("deps".into(), json!(self.dependencies));
        if let Some(arches) = self.exclusive_arch {
            out.insert("exclarch".into(), json!(arches));
        }
        if let Some(arches) = self.excluded_arch {
            out.insert("badarch".into(), json!(arches));
        }
        if spec || !self.subpackages.is_empty() {
            out.insert("subpacks".into(), json!(self.subpackages));
        }
        if !self.remote_assets.is_empty() {
            let assets: Vec<Object> = self
                .remote_assets
                .into_iter()
                .map(|asset| {
                    [
                        ("url", asset.url),
                        ("digest", asset.digest),
                        ("file", asset.file),
                        ("finalfile", asset.final_file),
                    ]
                    .into_iter()
                    .filter_map(|(key, value)| Some((key.into(), json!(value?))))
                    .collect()
                })
                .collect();
            out.insert("remoteassets".into(), json!(assets));
        }
        if spec {
            for (key, value) in [
                ("epoch", self.epoch),
                ("disttag", self.disttag),
                ("url", self.url),
                ("summary", self.summary),
                ("buildtarget", self.build_target),
                ("bcntsynctag", self.build_count_sync_tag),
            ] {
                if let Some(value) = value {
                    out.insert(key.into(), json!(value));
                }
            }
            for (key, values) in [
                ("prereqs", self.prerequisites),
                ("onlynative", self.only_native),
                ("alsonative", self.also_native),
                ("buildconstraint", self.build_constraints),
                ("moveassets", self.move_assets),
                ("dirassets", self.dir_assets),
            ] {
                if !values.is_empty() {
                    out.insert(key.into(), json!(values));
                }
            }
            for (key, on) in [
                ("configdependent", self.config_dependent),
                ("multiversion", self.multiversion),
                ("nativebuild", self.native_build),
                ("nouseforbuild", self.no_use_for_build),
            ] {
                if on {
                    out.insert(key.into(), json!(1));
                }
            }
            for (tag, bytes) in self.sources.into_iter().chain(self.patches) {
                insert_tag(&mut out, &tag, json!(bytes))?;
            }
            for (index, url) in self.urls {
                out.insert(format!("url{index}"), json!(url));
            }
            for (index, icons) in self.icons {
                let tag = if index == 0 {
                    "icon".into()
                } else {
                    format!("icon{index}")
                };
                out.insert(tag, json!(icons));
            }
        } else {
            for (tag, sources) in self.source_lists {
                insert_tag(&mut out, &tag, json!(sources))?;
            }
        }
        Ok((out, self.description))
    }
}

fn insert_tag(out: &mut Object, tag: &[u8], value: Value) -> Result<()> {
    ensure!(tag.is_ascii(), "non-ASCII model tag");
    let tag = std::str::from_utf8(tag)?;
    ensure!(!out.contains_key(tag), "duplicate model tag {tag}");
    out.insert(tag.into(), value);
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Spec {
    info: Info,
    #[serde(default)]
    diagnostics: Vec<Bytes>,
    #[serde(default)]
    suppressed_diagnostics: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Format {
    Debian,
    Arch,
    Apk,
}

impl Format {
    fn upstream(self) -> &'static str {
        match self {
            Self::Debian => "dsc",
            Self::Arch => "arch",
            Self::Apk => "apk",
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Recipe {
    Parsed { format: Format, info: Box<Info> },
    Failed { format: Format, error: String },
}

fn derive_profile(
    backend: &Object,
    description: Option<&Bytes>,
    providers: Option<&Value>,
    profile: &str,
) -> Result<Object> {
    let (unfiltered, conflict, describe) = match profile {
        "default" => (false, false, false),
        "backend" => (true, true, false),
        "full" => (true, true, true),
        "description" => (false, false, true),
        "conflicts" => (false, true, false),
        "unfiltered-prereqs" => (true, false, false),
        _ => bail!("unknown spec profile {profile:?}"),
    };
    let mut out = backend.clone();
    if !conflict && let Some(deps) = out.get_mut("deps").and_then(Value::as_array_mut) {
        for dep in deps {
            if let Some(prefix) = dep.as_array_mut().and_then(|bytes| bytes.first_mut())
                && *prefix == json!(b'!')
            {
                *prefix = json!(b'-');
            }
        }
    }
    if !unfiltered && let Some(prereqs) = out.get_mut("prereqs").and_then(Value::as_array_mut) {
        let file = |v: &Value| v.get(0).and_then(Value::as_u64) == Some(u64::from(b'/'));
        if prereqs.iter().any(file) {
            let providers = providers.and_then(Value::as_array).context(
                "file prerequisites require FileProvides from the same column and architecture",
            )?;
            prereqs.retain(|p| !file(p) || providers.iter().any(|pair| pair.get(0) == Some(p)));
            if prereqs.is_empty() {
                out.remove("prereqs");
            }
            out.insert("configdependent".into(), json!(1));
        }
    }
    if describe && let Some(description) = description {
        out.insert("description".into(), json!(description));
    }
    Ok(out)
}

fn spec(value: &Value, config: Option<&Value>, profiles: &[String]) -> Result<Value> {
    let arches = value
        .as_object()
        .context("spec model must be keyed by architecture")?;
    let mut out = Object::new();
    let default = ["default".into()];
    let profiles = if profiles.is_empty() {
        &default
    } else {
        profiles
    };
    for (arch, model) in arches {
        let model = Spec::deserialize(model).with_context(|| format!("spec model for {arch}"))?;
        let (backend, description) = model.info.canonical(true)?;
        let providers = config.and_then(|c| c.get(arch)?.get("config")?.get("fileprovides"));
        let mut results = Object::new();
        for profile in profiles {
            let result = derive_profile(&backend, description.as_ref(), providers, profile)?;
            let mut value = json!({"result": result, "warnings": model.diagnostics});
            if model.suppressed_diagnostics != 0 {
                value["warnings_suppressed"] = json!(model.suppressed_diagnostics);
            }
            results.insert(profile.clone(), value);
        }
        out.insert(arch.clone(), Value::Object(results));
    }
    Ok(Value::Object(out))
}

fn recipe(value: &Value) -> Result<Value> {
    let mut out = Object::new();
    for (arch, parsed) in value
        .as_object()
        .context("recipe model must be keyed by architecture")?
    {
        let mapped = match Recipe::deserialize(parsed)
            .with_context(|| format!("recipe model for {arch}"))?
        {
            Recipe::Parsed { format, info } => {
                json!({"buildtype": format.upstream(), "result": info.canonical(false)?.0})
            }
            Recipe::Failed { format, error } if error == "Malformed" => {
                json!({"buildtype": format.upstream(), "died": true})
            }
            Recipe::Failed { format, error } if error == "ResourceLimit" => {
                json!({"buildtype": format.upstream(), "error": "recipe parsing resource limit exceeded"})
            }
            Recipe::Failed { format, error } => {
                json!({"buildtype": format.upstream(), "error": error})
            }
        };
        out.insert(arch.clone(), mapped);
    }
    Ok(Value::Object(out))
}

fn prjconf(value: &Value) -> Result<Value> {
    let mut out = Object::new();
    for (arch, model) in value
        .as_object()
        .context("prjconf model must be keyed by architecture")?
    {
        let fields = model
            .get("config")
            .and_then(Value::as_object)
            .context("missing project config model")?;
        let mut config = Object::new();
        for (name, value) in fields {
            let key = match name.as_str() {
                "architecture" => "arch",
                "vm_install" => "vminstall",
                "run_scripts" => "runscripts",
                "ignore_rebuild" => "ignorerebuild",
                "also_native" => "alsonative",
                "only_native" => "onlynative",
                "repo_type" => "repotype",
                "pattern_type" => "patterntype",
                "constraints" => "constraint",
                "expand_flags" => "expandflags",
                "build_flags" => "buildflags",
                "publish_flags" => "publishflags",
                "repo_urls" => "repourl",
                "registry_urls" => "registryurl",
                "asset_urls" => "assetsurl",
                "publish_filter" => "publishfilter",
                "substitute_versions" => "substitute_vers",
                "file_provides" => "fileprovides",
                "export_filter" => "exportfilter",
                "opt_flags" => "optflags",
                "prefer_lookup" => "preferh",
                "ignore_lookup" => "ignoreh",
                "conflict_lookup" => "conflicth",
                "recipe_type" => "type",
                "binary_type" => "binarytype",
                "build_engine" => "buildengine",
                "release_templates" => "release@",
                "checkin_start" => "cicntstart",
                "release_program" => "releaseprg",
                "release_suffix" => "releasesuffix",
                "host_arch" => "hostarch",
                "single_export" => "singleexport",
                "raw_macros" => "rawmacros",
                "expand_flag_values" => "expandflag_values",
                "build_flag_values" => "buildflag_values",
                "publish_flag_values" => "publishflag_values",
                key => key,
            };
            if value.is_null() {
                continue;
            }
            let value = match key {
                "preferh" | "ignoreh" => {
                    let mut keys = Vec::<Bytes>::deserialize(value)?;
                    keys.sort_unstable();
                    json!(keys.into_iter().map(|key| (key, 1)).collect::<Vec<_>>())
                }
                "order" => {
                    let mut pairs = Vec::<(Bytes, u64)>::deserialize(value)?;
                    pairs.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
                    json!(pairs)
                }
                "expandflag_values" | "buildflag_values" | "publishflag_values" => {
                    sorted_pairs(value, |v| if v.is_null() { json!(1) } else { v })?
                }
                "substitute_vers" | "fileprovides" | "exportfilter" | "optflags" | "conflicth"
                | "substitute" => sorted_pairs(value, |v| v)?,
                _ => value.clone(),
            };
            config.insert(key.to_owned(), value);
        }
        if let Some(warnings) = model.get("warnings") {
            config.insert("warnings".into(), warnings.clone());
        }
        let mut projected = json!({"config": config});
        if let Some(probes) = model.get("macro_probes") {
            projected["probes"] = probes.clone();
        }
        out.insert(arch.clone(), projected);
    }
    Ok(Value::Object(out))
}

fn sorted_pairs(value: &Value, convert: impl Fn(Value) -> Value) -> Result<Value> {
    let mut pairs = Vec::<(Bytes, Value)>::deserialize(value)?;
    pairs.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
    Ok(json!(
        pairs
            .into_iter()
            .map(|(key, value)| (key, convert(value)))
            .collect::<Vec<_>>()
    ))
}

pub(crate) fn canonical(
    kind: &str,
    value: &Value,
    config: Option<&Value>,
    profiles: &[String],
) -> Result<Value> {
    match kind {
        "spec" => spec(value, config, profiles),
        "recipe" | "dsc" | "pkgbuild" | "apkbuild" | "control" => recipe(value),
        "prjconf" => prjconf(value),
        "version" | "rich" | "macros" => Ok(value.clone()),
        _ => bail!("no UBS model mapping for kind {kind:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_names_are_projected_without_losing_bytes_or_empty_arch_restrictions() -> Result<()> {
        let parsed = json!({"x86_64":{"info":{
            "name":[255], "dependencies":[[97]], "exclusive_arch":[],
            "subpackages":[[255]], "native_build":true, "sources":[[[115,111,117,114,99,101],[254]]]
        }}});
        let mapped = canonical("spec", &parsed, None, &["backend".into()])?;
        assert_eq!(
            mapped["x86_64"]["backend"]["result"],
            json!({
                "name":[255], "deps":[[97]], "exclarch":[], "subpacks":[[255]],
                "nativebuild":1, "source":[254]
            })
        );
        Ok(())
    }

    #[test]
    fn project_config_keeps_byte_order_and_distinguishes_a_flag_from_an_empty_argument()
    -> Result<()> {
        let config = json!({"x86_64":{
            "config":{
                "recipe_type":[115,112,101,99],
                "file_provides":[[[255],[[97]]], [[1],[[98]]]],
                "prefer_lookup":[[250],[22]],
                "build_flag_values":[[[2],null], [[1],[]]]
            },
            "warnings":[[255]],
            "macro_probes":{"example":{"output":[254]}}
        }});
        let mapped = canonical("prjconf", &config, None, &[])?;
        assert_eq!(
            mapped,
            json!({"x86_64":{
                "config":{
                    "type":[115,112,101,99],
                    "fileprovides":[[[1],[[98]]],[[255],[[97]]]],
                    "preferh":[[[22],1],[[250],1]],
                    "buildflag_values":[[[1],[]],[[2],1]],
                    "warnings":[[255]]
                },
                "probes":{"example":{"output":[254]}}
            }})
        );
        Ok(())
    }

    #[test]
    fn dependency_golden_profiles_project_from_backend() -> Result<()> {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../testdata/recipe/golden/spec/dependencies/expected.json"
        ))?;
        let provides = json!([(b"/usr/bin/kept", [b"tool-provider"])]);
        for profiles in fixture["result"]
            .as_object()
            .context("golden architectures")?
            .values()
        {
            let backend = profiles["backend"]["result"]
                .as_object()
                .context("backend profile")?;
            for profile in ["default", "conflicts", "unfiltered-prereqs"] {
                assert_eq!(
                    serde_json::to_vec(&derive_profile(backend, None, Some(&provides), profile)?)?,
                    serde_json::to_vec(&profiles[profile]["result"])?,
                    "{profile}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn description_golden_matches_only_profiles_that_request_it() -> Result<()> {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../testdata/recipe/golden/spec/identity/expected.json"
        ))?;
        for profiles in fixture["result"]
            .as_object()
            .context("golden architectures")?
            .values()
        {
            let base = profiles["default"]["result"]
                .as_object()
                .context("default profile")?;
            let text = Bytes::deserialize(&profiles["description"]["result"]["description"])?;
            assert!(!text.is_empty());
            assert_eq!(
                serde_json::to_vec(&derive_profile(base, Some(&text), None, "description")?)?,
                serde_json::to_vec(&profiles["description"]["result"])?,
            );
            let full = derive_profile(base, Some(&text), None, "full")?;
            assert_eq!(full["description"], json!(text));
            assert!(
                !derive_profile(base, Some(&text), None, "backend")?.contains_key("description")
            );
        }
        Ok(())
    }

    #[test]
    fn filtered_profile_requires_the_matching_architecture_config() {
        let parsed = json!({"x86_64":{"info":{"prerequisites":[[47,120]]}}});
        let other_arch = json!({"aarch64":{"config":{"fileprovides":[]}}});
        assert!(canonical("spec", &parsed, Some(&other_arch), &[]).is_err());
    }

    #[test]
    fn named_full_golden_has_the_backend_fields_plus_description() -> Result<()> {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../testdata/recipe/golden/spec/includes/expected.json"
        ))?;
        let result = fixture["result"]["x86_64"]["full"]["result"]
            .as_object()
            .context("full profile")?;
        let mut backend = result.clone();
        let description = backend
            .remove("description")
            .context("golden description")?;
        let description = Bytes::deserialize(&description)?;
        assert_eq!(
            serde_json::to_vec(&derive_profile(&backend, Some(&description), None, "full")?)?,
            serde_json::to_vec(&result)?,
        );
        Ok(())
    }
}
