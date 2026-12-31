//! Admission validation for immutable job payloads.

use ubs_buildrecipe::{prjconf::RepositoryFormat, recipe::RecipeType};
use ubs_model::{types::FileName, xml::BuildInfo, yocto::YoctoJobSpec};

pub(super) fn package_snapshot_valid(buildinfo: Option<&str>, recipe_type: Option<&str>) -> bool {
    let Some(info) = buildinfo.and_then(|xml| BuildInfo::from_job_xml(xml).ok()) else {
        return false;
    };
    // Legacy and pesign inputs need not name a recipe unless they disable checks.
    info.check != Some(false)
        || native_recipe_format(info)
            .is_some_and(|format| recipe_type.is_none_or(|kind| kind == format.recipe()))
}

fn native_recipe_format(info: BuildInfo) -> Option<RepositoryFormat> {
    let file = FileName::try_from(
        info.file
            .filter(|name| !name.is_empty())
            .or(info.specfile)?,
    )
    .ok()?;
    let name = file.as_str();
    let unprefixed = if name.starts_with("_service:") {
        name.rsplit_once(':').map_or(name, |(_, tail)| tail)
    } else {
        name
    };
    if name.len() > 255
        || name.chars().any(|ch| ch.is_whitespace() || ch.is_control())
        || unprefixed.starts_with("Dockerfile.")
    {
        return None;
    }
    match RecipeType::from_recipe_name(name.as_bytes())? {
        RecipeType::Spec => Some(RepositoryFormat::Rpm),
        RecipeType::Dsc => Some(RepositoryFormat::Debian),
        RecipeType::Arch => Some(RepositoryFormat::Arch),
        RecipeType::Apk => Some(RepositoryFormat::Apk),
        _ => None,
    }
}

/// Returns the write domain fixed in a valid execution snapshot.
pub(super) fn yocto_write_domain(task_spec: Option<&str>) -> Option<i64> {
    let spec = serde_json::from_str::<YoctoJobSpec>(task_spec?).ok()?;
    spec.validate().ok()?;
    spec.execution?.domain_chain.first().copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_requires_one_buildinfo_document() {
        for xml in [
            "<buildinfo/>",
            "<?xml version=\"1.0\"?>\n<buildinfo><legacy/></buildinfo>\n",
            "<buildinfo/><!-- saved by old scheduler -->\n",
        ] {
            assert!(package_snapshot_valid(Some(xml), None), "{xml}");
        }
        for xml in [
            "",
            "<other/>",
            "<buildinfo/><buildinfo><check>0</check></buildinfo>",
            "<buildinfo/>unexpected text",
            "<buildinfo/><",
            "<buildinfo><check/></buildinfo>",
            "<buildinfo><check>1</check><check>0</check></buildinfo>",
        ] {
            assert!(!package_snapshot_valid(Some(xml), None), "{xml}");
        }
    }
}
