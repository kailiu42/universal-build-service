//! Offline wire compatibility tests using factual metadata from OBS exports.

use std::{collections::BTreeMap, fmt::Debug};

use pretty_assertions::assert_eq;
use quick_xml::{Reader, XmlVersion, events::Event};
use serde::{Serialize, de::DeserializeOwned};
use ubs_model::{
    service::ServiceMode,
    xml::{
        self, BuildInfo, Constraints, Link, Multibuild, PackageMeta, ProjectMeta, Services,
        constraints::SizeUnit, link::LinkPatch, package::PackageChild, project::ProjectChild,
    },
};

macro_rules! fixture {
    ($name:literal) => {
        include_str!(concat!("fixtures/real_xml_corpus/", $name, ".xml"))
    };
}

#[test]
fn leap_project_metadata() {
    let meta: ProjectMeta = round_trip(fixture!("leap-project-meta"));
    assert_eq!(
        meta.name.as_ref().map(|name| name.as_str()),
        Some("openSUSE:Leap:16.0")
    );
    assert!(meta.children.iter().any(|child| matches!(
        child,
        ProjectChild::ScmSync(url) if url == "https://src.opensuse.org/openSUSE/Leap#leap-16.0"
    )));
    let repositories: Vec<_> = meta
        .children
        .iter()
        .filter_map(|child| match child {
            ProjectChild::Repository(repo) => Some(repo.name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(repositories, ["standard", "product", "ports"]);
}

#[test]
fn leap_backports_publish_overrides() {
    use xml::project::FlagRule;

    let meta: ProjectMeta = round_trip(fixture!("leap-backports-project-meta"));
    let Some(rules) = meta.children.iter().find_map(|child| match child {
        ProjectChild::Publish(flags) => Some(flags.rules.as_slice()),
        _ => None,
    }) else {
        panic!("Backports project should declare publishing rules");
    };
    let [FlagRule::Disable(default), FlagRule::Enable(product)] = rules else {
        panic!("expected a global disable before the product override");
    };
    assert!(default.arch.is_none() && default.repository.is_none());
    assert_eq!(
        product.repository.as_ref().map(|repo| repo.as_str()),
        Some("product")
    );
}

#[test]
fn euler_project_repository_paths() {
    use xml::project::RepositoryChild;

    const CASES: [(&str, &str, &[usize]); 3] = [
        (
            fixture!("euler-lts-project-meta"),
            "openEuler:24.03:LTS",
            &[1, 1],
        ),
        (
            fixture!("euler-epol-project-meta"),
            "openEuler:24.03:LTS:Epol",
            &[2, 2],
        ),
        (
            fixture!("euler-baseos-project-meta"),
            "openEuler:24.03:LTS:selfbuild:BaseOS",
            &[0, 0, 0, 0],
        ),
    ];
    for (original, project, path_counts) in CASES {
        let meta: ProjectMeta = round_trip(original);
        assert_eq!(meta.name.as_ref().map(|name| name.as_str()), Some(project));
        assert_eq!(meta.title.as_deref(), Some(""));
        assert_eq!(meta.description.as_deref(), Some(""));
        let actual: Vec<_> = meta
            .children
            .iter()
            .filter_map(|child| match child {
                ProjectChild::Repository(repo) => Some(
                    repo.children
                        .iter()
                        .filter(|entry| matches!(entry, RepositoryChild::Path(_)))
                        .count(),
                ),
                _ => None,
            })
            .collect();
        assert_eq!(actual, path_counts, "{project}");
    }
}

#[test]
fn slfo_package_metadata() {
    let meta: PackageMeta = round_trip(fixture!("slfo-imagemagick-package-meta"));
    assert_eq!(
        meta.project.as_ref().map(|name| name.as_str()),
        Some("SUSE:SLFO:1.2")
    );
    assert_eq!(
        meta.children,
        [PackageChild::Url(
            "https://src.opensuse.org/products/SLFO".into()
        )]
    );
}

#[test]
fn legacy_packages_and_modern_flavors() {
    let manifest: Multibuild = round_trip(fixture!("slfo-imagemagick-multibuild"));
    assert_eq!(
        manifest.packages,
        [
            "config_open",
            "config_limited",
            "config_secure",
            "config_websafe"
        ]
    );
    let manifest: Multibuild = round_trip(fixture!("leap-kiwi-multibuild"));
    assert_eq!(
        manifest.flavors,
        [
            "kvm-and-xen",
            "kvm",
            "VMware",
            "Vagrant",
            "MS-HyperV",
            "Cloud",
            "RaspberryPi",
            "s390x-kvm",
            "s390x-Cloud",
            "s390x-dasd",
            "s390x-dasd-Cloud",
            "s390x-fcp",
            "s390x-fcp-Cloud",
            "ppc64le-4096-raw",
            "ppc64le-4096-qcow2",
        ]
    );
}

#[test]
fn leap_branch_link() {
    let link: Link = round_trip(fixture!("leap-box2d-link"));
    assert_eq!(
        link.project.as_ref().map(|name| name.as_str()),
        Some("openSUSE:Factory")
    );
    assert_eq!(
        link.baserev.as_ref().map(|rev| rev.as_str()),
        Some("005c98abd4b855f27d498a7a13410bdb")
    );
    assert_eq!(link.patches[0].operations, [LinkPatch::Branch]);
}

#[test]
fn tools_package_alias_link() {
    let link: Link = round_trip(fixture!("tools-python-pbr-doc-link"));
    assert!(link.project.is_none());
    assert_eq!(
        link.package.as_ref().map(|name| name.as_str()),
        Some("python-pbr")
    );
    assert_eq!(link.cicount, Some(xml::link::CheckInCount::Copy));
}

#[test]
fn slfo_service_plan() {
    let original = fixture!("slfo-glib2-service");
    let services = Services::parse(original.as_bytes()).expect("parse glib2 service");
    assert_eq!(services.raw(), original.as_bytes());
    assert_eq!(
        services
            .plan()
            .steps()
            .iter()
            .map(|step| (step.name.as_str(), step.mode))
            .collect::<Vec<_>>(),
        [
            ("obs_scm", ServiceMode::Manual),
            ("tar", ServiceMode::BuildTime),
            ("recompress", ServiceMode::BuildTime),
            ("set_version", ServiceMode::Manual),
        ]
    );
    let encoded = xml::services::to_xml(services.plan()).expect("encode glib2 service plan");
    assert_eq!(document(&encoded), document(original));
    assert_eq!(
        Services::parse(encoded.as_bytes())
            .expect("decode serialized glib2 service plan")
            .plan(),
        services.plan()
    );
}

#[test]
fn euler_kernel_service_is_not_an_allowed_server_program() {
    use ubs_model::service::{ServiceParameterError, ServicePlanError};
    use xml::ServicesError;

    let input = fixture!("euler-kernel-service");
    assert!(matches!(
        Services::parse(input.as_bytes()),
        Err(ServicesError::Plan(ServicePlanError::Step {
            position: 1,
            service,
            source: ServiceParameterError::UnsupportedProgram,
        })) if service.as_str() == "tar_scm_kernel_repo"
    ));
}

#[test]
fn slfo_worker_constraints() {
    let constraints: Constraints = round_trip(fixture!("slfo-firefox-constraints"));
    assert_eq!(
        constraints
            .hardware
            .and_then(|hardware| hardware.disk)
            .map(|disk| disk.size),
        Some(xml::constraints::Size {
            unit: SizeUnit::Gibibytes,
            value: 50.,
        })
    );
    assert_eq!(constraints.host_labels[0].exclude, Some(true));
    let rules = &constraints.overwrites;
    assert_eq!(rules.len(), 2);
    assert_eq!(rules[0].conditions.architectures[1].as_str(), "armv7l");
    assert_eq!(rules[1].conditions.architectures[0].as_str(), "aarch64");
}

#[test]
fn leap_and_slfo_worker_overrides() {
    use xml::constraints::{Sandbox, Size};

    let thunderbird: Constraints = round_trip(fixture!("leap-thunderbird-constraints"));
    assert_eq!(
        thunderbird.overwrites[0]
            .hardware
            .as_ref()
            .and_then(|hardware| hardware.memory_per_job)
            .map(|capacity| capacity.size),
        Some(Size {
            unit: SizeUnit::Mebibytes,
            value: 2500.,
        })
    );
    let kernel: Constraints = round_trip(fixture!("slfo-kernel-constraints"));
    let [jobs, kvm, xen] = kernel.overwrites.as_slice() else {
        panic!("expected jobs, KVM and Xen overrides");
    };
    assert_eq!(jobs.hardware.as_ref().and_then(|hw| hw.jobs), Some(8));
    assert_eq!(kvm.conditions.packages[1], "kernel-source:kernel-obs-qa");
    assert_eq!(kvm.sandboxes[0].value, Sandbox::Kvm);
    assert_eq!(xen.sandboxes[0].value, Sandbox::Xen);
}

#[test]
fn slfo_rpm_buildinfo() {
    let build: BuildInfo = round_trip(fixture!("slfo-imagemagick-buildinfo"));
    assert_eq!(
        build.arch.as_ref().map(|arch| arch.as_str()),
        Some("x86_64")
    );
    assert_eq!(build.debuginfo, Some(false));
    let [lua, util] = &build.build_dependencies[..] else {
        panic!("expected two dependencies in the excerpt");
    };
    assert_eq!(lua.name.as_deref(), Some("liblua5_4-5"));
    assert_eq!(lua.preinstall, Some(true));
    assert_eq!(lua.notmeta, Some(true));
    assert_eq!(util.name.as_deref(), Some("util-linux"));
    assert_eq!(util.vminstall, Some(true));
}

// These focused combinations are authored tests, not upstream exports.
#[test]
fn synthetic_flag_matrix_and_package_overrides() {
    let _: ProjectMeta = round_trip(
        r#"<project name="Test">
  <build><disable/><enable repository="standard"/><disable arch="i586"/></build>
  <publish><disable/><enable repository="standard" arch="x86_64"/></publish>
  <useforbuild><enable/><disable repository="standard" arch="i586"/></useforbuild>
  <debuginfo><enable/><disable repository="standard"/></debuginfo>
  <check><enable/><disable arch="aarch64"/><enable repository="standard" arch="aarch64"/></check>
</project>"#,
    );
    let _: PackageMeta = round_trip(
        r#"<package name="example" project="Test">
  <devel project="Development" package="example"/>
  <build><disable/><enable repository="standard" arch="x86_64"/></build>
  <scmsync>https://example.invalid/repo#stable</scmsync>
  <bcntsynctag>example</bcntsynctag>
  <url>https://example.invalid/example</url>
</package>"#,
    );
}

#[test]
fn synthetic_ordered_link_operations_and_rpm_flags() {
    let _: Link = round_trip(
        r#"<link project="Test" package="example" rev="7" baserev="6" cicount="copy">
  <patches>
    <branch/>
    <apply name="first.patch"/>
    <topadd>BuildRequires: cmake</topadd>
    <delete name="old.patch"/>
  </patches>
</link>"#,
    );
    let _: BuildInfo = round_trip(
        r#"<buildinfo>
  <bdep name="target-tool" epoch="2" cbpreinstall="1" noinstall="0"/>
  <bdep name="host-tool" preinstall="1" vminstall="1" notmeta="1" noinstall="1"/>
</buildinfo>"#,
    );
}

#[test]
fn synthetic_service_modes_and_repeated_params() {
    let original = r#"<services>
  <service name="recompress" mode="disabled">
    <param name="file">*.tar</param>
    <param name="file">*.cpio</param>
    <param name="compression">zstd</param>
  </service>
  <service name="set_version" mode="localonly"/>
  <service name="set_version" mode="trylocal"/>
</services>"#;
    let services = Services::parse(original.as_bytes()).expect("parse service mode cases");
    assert_eq!(
        document(&xml::services::to_xml(services.plan()).expect("encode service mode cases")),
        document(original)
    );
}

fn round_trip<T>(original: &str) -> T
where
    T: DeserializeOwned + Serialize + PartialEq + Debug,
{
    let parsed = xml::from_str(original).expect("decode corpus XML");
    let encoded = xml::to_string(&parsed).expect("encode corpus XML");
    assert_eq!(document(&encoded), document(original));
    assert_eq!(
        xml::from_str::<T>(&encoded).expect("decode serialized corpus XML"),
        parsed
    );
    parsed
}

#[derive(Debug, PartialEq, Eq)]
struct Element {
    name: String,
    attributes: BTreeMap<String, String>,
    children: Vec<Self>,
    text: String,
}

// Compare the original, not just two DTOs: both decodes could drop the same
// field. Preserve significant text, attributes, and the order of repeated
// siblings. Relax NG permits different constraint fields to be interleaved.
fn document(xml: &str) -> Element {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().expand_empty_elements = true;
    reader.config_mut().enable_all_checks(true);
    let mut stack: Vec<Element> = Vec::new();
    let mut root = None;
    loop {
        match reader.read_event().expect("read corpus XML event") {
            Event::Start(tag) => stack.push(Element {
                name: tag.name().into_inner().into(),
                attributes: tag
                    .attributes()
                    .map(|attr| {
                        let attr = attr.expect("read corpus XML attribute");
                        (
                            attr.key.into_inner().into(),
                            attr.normalized_value(XmlVersion::Implicit1_0)
                                .expect("normalize corpus XML attribute")
                                .into_owned(),
                        )
                    })
                    .collect(),
                children: Vec::new(),
                text: String::new(),
            }),
            Event::End(_) => {
                let mut element = stack.pop().expect("start tag for corpus XML end tag");
                if !element.children.is_empty() && element.text.trim().is_empty() {
                    element.text.clear();
                }
                if matches!(element.name.as_str(), "constraints" | "hardware") {
                    element
                        .children
                        .sort_by(|left, right| left.name.cmp(&right.name));
                }
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(element);
                } else {
                    assert!(root.replace(element).is_none(), "multiple XML roots");
                }
            }
            Event::Text(text) => {
                let text = text.xml10_content();
                if let Some(element) = stack.last_mut() {
                    element.text.push_str(&text);
                } else {
                    assert!(text.trim().is_empty(), "content outside XML root");
                }
            }
            Event::CData(text) => stack
                .last_mut()
                .expect("CDATA inside a corpus XML element")
                .text
                .push_str(&text.xml10_content()),
            Event::GeneralRef(reference) => {
                let text = &mut stack
                    .last_mut()
                    .expect("reference inside a corpus XML element")
                    .text;
                if let Some(ch) = reference
                    .resolve_char_ref()
                    .expect("valid character reference")
                {
                    text.push(ch);
                } else {
                    text.push_str(
                        quick_xml::escape::resolve_xml_entity(&reference)
                            .expect("predefined XML entity"),
                    );
                }
            }
            Event::Comment(_) | Event::Decl(_) => {}
            Event::Eof => {
                assert!(stack.is_empty(), "unclosed XML root");
                return root.expect("corpus XML root element");
            }
            other => panic!("unexpected XML event: {other:?}"),
        }
    }
}
