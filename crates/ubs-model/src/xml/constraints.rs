//! Build worker requirements declared in an OBS `_constraints` file.

use serde::{Deserialize, Serialize};

use super::serde_helpers::booltf;
use crate::types::Arch;

/// Default worker requirements followed by condition-specific overrides.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename = "constraints")]
pub struct Constraints {
    /// Required or excluded worker labels.
    #[serde(rename = "hostlabel", default, skip_serializing_if = "Vec::is_empty")]
    pub host_labels: Vec<TextRequirement<String>>,
    /// Required or excluded worker sandboxes.
    #[serde(rename = "sandbox", default, skip_serializing_if = "Vec::is_empty")]
    pub sandboxes: Vec<TextRequirement<Sandbox>>,
    /// Kernel requirements.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub linux: Option<Linux>,
    /// Hardware requirements.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hardware: Option<Hardware>,
    /// Overrides in declaration order.
    #[serde(rename = "overwrite", default, skip_serializing_if = "Vec::is_empty")]
    pub overwrites: Vec<Overwrite>,
}

/// Requirements that override defaults when their conditions match.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Overwrite {
    /// Architecture and package selection for these requirements.
    pub conditions: Conditions,
    /// Worker label overrides.
    #[serde(rename = "hostlabel", default, skip_serializing_if = "Vec::is_empty")]
    pub host_labels: Vec<TextRequirement<String>>,
    /// Worker sandbox overrides.
    #[serde(rename = "sandbox", default, skip_serializing_if = "Vec::is_empty")]
    pub sandboxes: Vec<TextRequirement<Sandbox>>,
    /// Kernel requirement overrides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub linux: Option<Linux>,
    /// Hardware requirement overrides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hardware: Option<Hardware>,
}

/// Architecture and build package filters on an override.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conditions {
    /// Architectures in declaration order.
    #[serde(rename = "arch", default, skip_serializing_if = "Vec::is_empty")]
    pub architectures: Vec<Arch>,
    /// Build package selectors in declaration order.
    #[serde(rename = "package", default, skip_serializing_if = "Vec::is_empty")]
    pub packages: Vec<String>,
}

/// A label, CPU flag, or sandbox and its optional exclusion attribute.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextRequirement<T> {
    /// An explicit exclusion (`true`) or inclusion (`false`), if present.
    #[serde(
        rename = "@exclude",
        default,
        skip_serializing_if = "Option::is_none",
        with = "booltf"
    )]
    pub exclude: Option<bool>,
    /// The label, flag, or sandbox named by the requirement.
    #[serde(rename = "$text")]
    pub value: T,
}

/// A sandbox selector recognized by the OBS constraints schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum Sandbox {
    /// Chroot isolation.
    Chroot,
    /// LXC container.
    Lxc,
    /// KVM virtual machine.
    Kvm,
    /// Xen virtual machine.
    Xen,
    /// Any sandbox the dispatcher considers secure.
    Secure,
}

/// Kernel flavor and version requirements.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Linux {
    /// Kernel version bounds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<LinuxVersion>,
    /// Kernel flavor.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flavor: Option<String>,
}

/// Optional kernel version bounds, retaining OBS version strings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinuxVersion {
    /// Maximum accepted kernel version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<String>,
    /// Minimum accepted kernel version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<String>,
}

/// Worker hardware requirements.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Hardware {
    /// Required or excluded CPU flags.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu: Option<Cpu>,
    /// Minimum processor count.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub processors: Option<i64>,
    /// Minimum supported number of parallel jobs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jobs: Option<i64>,
    /// Minimum disk space.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk: Option<SizeConstraint>,
    /// Minimum total memory, including swap.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<SizeConstraint>,
    /// Minimum total memory per parallel job.
    #[serde(rename = "memoryperjob", skip_serializing_if = "Option::is_none")]
    pub memory_per_job: Option<SizeConstraint>,
    /// Minimum physical memory, excluding swap.
    #[serde(rename = "physicalmemory", skip_serializing_if = "Option::is_none")]
    pub physical_memory: Option<SizeConstraint>,
}

/// Worker CPU requirements.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cpu {
    /// Required or excluded flags in declaration order.
    #[serde(rename = "flag", default, skip_serializing_if = "Vec::is_empty")]
    pub flags: Vec<TextRequirement<String>>,
}

/// A hardware capacity requirement containing a nested `<size>` element.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SizeConstraint {
    /// Capacity in the specified unit.
    pub size: Size,
}

/// The numeric value and original unit of a capacity requirement.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Size {
    /// Unit used in the document, without conversion to bytes.
    #[serde(rename = "@unit")]
    pub unit: SizeUnit,
    /// Capacity, which can be fractional.
    #[serde(rename = "$text")]
    pub value: f64,
}

/// Binary capacity units used by the OBS constraints schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum SizeUnit {
    /// Kibibytes.
    #[serde(rename = "K")]
    Kibibytes,
    /// Mebibytes.
    #[serde(rename = "M")]
    Mebibytes,
    /// Gibibytes.
    #[serde(rename = "G")]
    Gibibytes,
    /// Tebibytes.
    #[serde(rename = "T")]
    Tebibytes,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xml::{from_str_strict, to_string};

    #[test]
    fn constraints_preserve_units_sandboxes_and_ordered_overrides() {
        let input = r#"<constraints>
          <sandbox exclude="true">chroot</sandbox>
          <hardware>
            <processors>8</processors>
            <jobs>4</jobs>
            <memory><size unit="G">2.5</size></memory>
            <memoryperjob><size unit="M">500</size></memoryperjob>
          </hardware>
          <sandbox>secure</sandbox>
          <overwrite>
            <conditions>
              <arch>x86_64</arch><arch>aarch64</arch>
              <package>client</package><package>server</package>
            </conditions>
            <hardware><disk><size unit="T">1</size></disk></hardware>
          </overwrite>
          <overwrite>
            <conditions><package>client</package></conditions>
            <sandbox exclude="false">kvm</sandbox>
          </overwrite>
        </constraints>"#;
        let doc: Constraints = from_str_strict(input).unwrap();
        assert_eq!(
            doc.sandboxes
                .iter()
                .map(|entry| (entry.value, entry.exclude))
                .collect::<Vec<_>>(),
            [(Sandbox::Chroot, Some(true)), (Sandbox::Secure, None)],
        );
        let hardware = doc.hardware.as_ref().unwrap();
        assert_eq!((hardware.processors, hardware.jobs), (Some(8), Some(4)));
        assert_eq!(
            hardware.memory.unwrap().size,
            Size {
                unit: SizeUnit::Gibibytes,
                value: 2.5,
            },
        );
        assert_eq!(
            hardware.memory_per_job.unwrap().size.unit,
            SizeUnit::Mebibytes
        );
        let [first, second] = doc.overwrites.as_slice() else {
            panic!("expected two overrides");
        };
        assert_eq!(
            first
                .conditions
                .architectures
                .iter()
                .map(Arch::as_str)
                .collect::<Vec<_>>(),
            ["x86_64", "aarch64"],
        );
        assert_eq!(first.conditions.packages, ["client", "server"]);
        assert_eq!(
            first.hardware.as_ref().unwrap().disk.unwrap().size.unit,
            SizeUnit::Tebibytes
        );
        assert_eq!(second.conditions.packages, ["client"]);
        assert_eq!(second.sandboxes[0].exclude, Some(false));
        assert_eq!(
            from_str_strict::<Constraints>(&to_string(&doc).unwrap()).unwrap(),
            doc
        );
    }
}
