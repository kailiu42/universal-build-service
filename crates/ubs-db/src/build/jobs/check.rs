//! Admission validation for immutable job payloads.

use ubs_buildrecipe::{prjconf::RepositoryFormat, recipe::RecipeType};
use ubs_model::{types::FileName, xml::BuildInfo, yocto::YoctoJobSpec};

use super::yocto::{YoctoDispatchKind, YoctoDispatchSpec, YoctoPrepareSpec};

pub(super) fn package_snapshot(
    buildinfo: Option<&str>,
    recipe_type: Option<&str>,
) -> Option<BuildInfo> {
    let info = BuildInfo::from_job_xml(buildinfo?).ok()?;
    // Legacy and pesign inputs need not name a recipe unless they disable checks.
    (info.check != Some(false)
        || native_recipe_format(&info)
            .is_some_and(|format| recipe_type.is_none_or(|kind| kind == format.recipe())))
    .then_some(info)
}

fn native_recipe_format(info: &BuildInfo) -> Option<RepositoryFormat> {
    let file = FileName::try_from(
        info.file
            .as_deref()
            .filter(|name| !name.is_empty())
            .or(info.specfile.as_deref())?,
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

/// Returns the valid execution snapshot and its fixed write domain.
pub(super) fn yocto_snapshot(
    kind: YoctoDispatchKind,
    task_spec: Option<&str>,
) -> Option<(YoctoDispatchSpec, i64)> {
    let task_spec = task_spec?;
    match kind {
        YoctoDispatchKind::Build => {
            let spec = serde_json::from_str::<Box<YoctoJobSpec>>(task_spec).ok()?;
            spec.validate().ok()?;
            let domain = *spec.execution.as_ref()?.domain_chain.first()?;
            Some((YoctoDispatchSpec::Build(spec), domain))
        }
        YoctoDispatchKind::Prepare => {
            let spec = serde_json::from_str::<YoctoPrepareSpec>(task_spec).ok()?;
            let digest = spec.executor_image.strip_prefix("sha256:")?;
            let domain = spec.domain_id;
            (domain > 0
                && digest.len() == 64
                && digest
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
            .then_some((YoctoDispatchSpec::Prepare(spec), domain))
        }
    }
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
            assert!(package_snapshot(Some(xml), None).is_some(), "{xml}");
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
            assert!(package_snapshot(Some(xml), None).is_none(), "{xml}");
        }
    }
}
