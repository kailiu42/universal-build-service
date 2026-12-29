mod support;

use support::{Schema, assert_contract};
use ubs_model::xml::package::PackageChild;
use ubs_model::xml::project::{FlagRule, ProjectChild};
use ubs_model::xml::{PackageMeta, ProjectMeta, XmlError, from_str, from_str_strict};

const PROJECT_SCHEMA: Option<Schema> = Some(Schema::Rng("project.rng"));

#[test]
fn metadata_check_rules_round_trip_with_scope_and_order() {
    let check = r#"
  <useforbuild><enable/></useforbuild>
  <check>
    <disable/>
    <enable arch="x86_64" repository="standard"/>
  </check>
  <binarydownload><enable/></binarydownload>
"#;
    let project_xml = format!("<project>{check}</project>");
    let package_xml = format!("<package>{check}</package>");
    let project = from_str_strict::<ProjectMeta>(&project_xml).expect("project metadata");
    let package = from_str_strict::<PackageMeta>(&package_xml).expect("package metadata");
    let [
        ProjectChild::UseForBuild(_),
        ProjectChild::Check(project),
        ProjectChild::BinaryDownload(_),
    ] = project.children.as_slice()
    else {
        panic!("expected ordered project flag sets");
    };
    let [
        PackageChild::UseForBuild(_),
        PackageChild::Check(package),
        PackageChild::BinaryDownload(_),
    ] = package.children.as_slice()
    else {
        panic!("expected ordered package flag sets");
    };
    assert_eq!(project, package);
    let [FlagRule::Disable(global), FlagRule::Enable(scoped)] = project.rules.as_slice() else {
        panic!("expected ordered check rules");
    };
    assert!(global.arch.is_none() && global.repository.is_none());
    assert_eq!(
        scoped.arch.as_ref().map(|arch| arch.as_str()),
        Some("x86_64")
    );
    assert_eq!(
        scoped.repository.as_ref().map(|repo| repo.as_str()),
        Some("standard")
    );
    assert_contract::<ProjectMeta>(&project_xml, None);
    assert_contract::<PackageMeta>(&package_xml, None);
}

#[test]
fn project_meta_rejects_historical_repo_name_with_colon() {
    let input = r#"<project name="demo"><title/><description/><repository name="kde4:factory"><arch>x86_64</arch></repository></project>"#;

    assert!(
        from_str::<ProjectMeta>(input).is_err(),
        "repository names containing colons are forbidden"
    );
}

#[test]
fn project_meta_preserves_interleaved_flags_and_repository_children() {
    // RELAX NG interleaves these elements, so grouping repeated names would change the wire order.
    let input = r#"<project kind="maintenance">
  <title>Maintenance</title>
  <description/>
  <link project="Base:One" vrevmode="extend"/>
  <person userid="maintainer" role="maintainer"/>
  <link project="Base:Two" vrevmode="unextend"/>
  <url>https://example.org/maintenance</url>
  <devel project="Base:Next"/>
  <lock><enable/></lock>
  <build>
    <disable/>
    <enable arch="x86_64"/>
    <disable repository="standard" arch="i586"/>
    <enable repository="bootstrap"/>
  </build>
  <repository name="standard" rebuild="direct" block="local" linkedbuild="alldirect_or_localdep">
    <path project="Base:One" repository="standard"/>
    <download arch="x86_64" url="https://example.org/repo" repotype="rpmmd">
      <pubkey>key material</pubkey>
      <master url="https://example.org/master"/>
      <archfilter>x86_64, noarch</archfilter>
    </download>
    <arch>x86_64</arch>
    <path project="Base:Two" repository="tools"/>
    <hostsystem project="Base:Two" repository="cross"/>
    <releasetarget project="Release" repository="standard" trigger="obsgendiff"/>
    <arch>i586</arch>
  </repository>
  <group groupid="release_team" role="reviewer"/>
  <maintenance><maintains project="Base:One"/><maintains project="Base:Two"/></maintenance>
</project>"#;
    assert_contract::<ProjectMeta>(input, PROJECT_SCHEMA);
}

#[test]
fn project_meta_retains_backend_config_and_expanded_repository_fields() {
    let input = r#"<project name="Remote:Base">
  <title/>
  <description>Mounted base project</description>
  <scmsync>https://example.org/scm#main</scmsync>
  <config>Macros:
%_vendor obs
:Macros</config>
  <remoteurl>https://example.org/public</remoteurl>
  <remoteproject>Base</remoteproject>
  <mountproject>Remote</mountproject>
  <repository name="standard">
    <base project="Remote:Base" repository="initial"/>
    <arch>x86_64</arch>
    <status>disabled</status>
    <crosshostarch>x86_64</crosshostarch>
  </repository>
</project>"#;
    assert_contract::<ProjectMeta>(input, None);
}

#[test]
fn package_meta_round_trips_backend_only_flags() {
    assert_contract::<PackageMeta>(
        r#"<package name="example">
  <disable arch="i586"/>
  <enable repository="bootstrap"/>
  <disable repository="test"/>
  <access><disable/></access>
</package>"#,
        None,
    );
}

#[test]
fn unknown_flag_child_is_skipped_in_responses_and_rejected_in_requests() {
    let input = r#"<project>
  <title/><description/>
  <build><enable/><future><subtree/></future><disable arch="i586"/></build>
</project>"#;

    let project =
        from_str::<ProjectMeta>(input).expect("future flag elements should not break consumers");
    let [ProjectChild::Build(build)] = project.children.as_slice() else {
        panic!("expected a build flag set, got {:?}", project.children);
    };
    assert!(matches!(
        build.rules.as_slice(),
        [FlagRule::Enable(_), FlagRule::Disable(_)]
    ));
    assert!(matches!(
        from_str_strict::<ProjectMeta>(input),
        Err(XmlError::Unsupported { .. })
    ));
}
