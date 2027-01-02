//! Field-level authorization for replacing an otherwise editable resource policy.

use ubs_model::types::{ExecutionProviderPolicy, ResourcePolicy};

#[derive(Debug, Clone, Copy)]
pub(crate) enum Editor {
    Maintainer,
    Admin,
}

pub(crate) const EXECUTION_PROVIDER_VALUES: [Option<ExecutionProviderPolicy>; 6] = [
    None,
    Some(ExecutionProviderPolicy::Auto),
    Some(ExecutionProviderPolicy::Kvm),
    Some(ExecutionProviderPolicy::Podman),
    Some(ExecutionProviderPolicy::K8sUserns),
    Some(ExecutionProviderPolicy::K8sKata),
];

/// The scope being edited and, for a package, its project's explicit provider.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Scope {
    Project,
    Package {
        project: Option<ExecutionProviderPolicy>,
    },
}

impl Scope {
    /// Reports which fields a proposed replacement is not authorized to change.
    pub(crate) fn denied_fields(
        self,
        editor: Editor,
        old: &ResourcePolicy,
        new: &ResourcePolicy,
    ) -> Vec<&'static str> {
        if matches!(editor, Editor::Admin) {
            return Vec::new();
        }
        [
            (
                "execution_provider",
                !self.may_set_execution_provider(
                    editor,
                    old.execution_provider,
                    new.execution_provider,
                ),
            ),
            ("worker_pool", old.worker_pool != new.worker_pool),
            ("cap_cpu", old.cap_cpu != new.cap_cpu),
            ("cap_memory", old.cap_memory != new.cap_memory),
            ("cap_disk", old.cap_disk != new.cap_disk),
        ]
        .into_iter()
        .filter_map(|(field, denied)| denied.then_some(field))
        .collect()
    }

    /// Reports whether an editor may set an explicit value or restore inheritance.
    pub(crate) fn may_set_execution_provider(
        self,
        editor: Editor,
        old: Option<ExecutionProviderPolicy>,
        new: Option<ExecutionProviderPolicy>,
    ) -> bool {
        if matches!(editor, Editor::Admin) {
            return true;
        }
        let fallback = match self {
            Self::Project => ExecutionProviderPolicy::Auto,
            Self::Package { project } => project.unwrap_or_default(),
        };
        let old = old.unwrap_or(fallback);
        old == ExecutionProviderPolicy::Auto || old == new.unwrap_or(fallback)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ExecutionProviderPolicy::{Auto, K8sKata, K8sUserns, Kvm, Podman};

    #[test]
    fn maintainers_can_pin_auto_but_cannot_switch_or_relax_concrete_providers() {
        let package = Scope::Package {
            project: Some(K8sKata),
        };
        for (scope, old, new, allowed) in [
            (Scope::Project, None, Some(Kvm), true),
            (Scope::Project, Some(Kvm), None, false),
            (Scope::Project, Some(Kvm), Some(Podman), false),
            (Scope::Project, Some(Podman), Some(Kvm), false),
            (package, None, Some(K8sKata), true),
            (package, Some(K8sKata), None, true),
            (package, None, Some(Auto), false),
            (package, None, Some(K8sUserns), false),
            (package, Some(Kvm), None, false),
            (package, Some(Auto), Some(K8sUserns), true),
        ] {
            assert_eq!(
                scope.may_set_execution_provider(Editor::Maintainer, old, new),
                allowed,
                "{scope:?}: {old:?} -> {new:?}",
            );
            assert!(scope.may_set_execution_provider(Editor::Admin, old, new));
        }
    }

    #[test]
    fn a_maintainer_can_neither_set_nor_change_nor_clear_each_admin_field() {
        let empty = ResourcePolicy::default();
        let filled = ResourcePolicy {
            worker_pool: Some("fast".into()),
            cap_cpu: Some(1_000),
            cap_memory: Some(1 << 30),
            cap_disk: Some(1 << 30),
            ..Default::default()
        };
        for (field, changed) in [
            (
                "worker_pool",
                ResourcePolicy {
                    worker_pool: Some("slow".into()),
                    ..filled.clone()
                },
            ),
            (
                "cap_cpu",
                ResourcePolicy {
                    cap_cpu: Some(2_000),
                    ..filled.clone()
                },
            ),
            (
                "cap_memory",
                ResourcePolicy {
                    cap_memory: Some(2 << 30),
                    ..filled.clone()
                },
            ),
            (
                "cap_disk",
                ResourcePolicy {
                    cap_disk: Some(2 << 30),
                    ..filled.clone()
                },
            ),
        ] {
            assert_eq!(
                Scope::Project.denied_fields(Editor::Maintainer, &filled, &changed),
                [field],
            );
        }
        let admin_fields = ["worker_pool", "cap_cpu", "cap_memory", "cap_disk"];
        for (old, new) in [(&empty, &filled), (&filled, &empty)] {
            assert_eq!(
                Scope::Project.denied_fields(Editor::Maintainer, old, new),
                admin_fields,
            );
            assert!(
                Scope::Project
                    .denied_fields(Editor::Admin, old, new)
                    .is_empty()
            );
        }

        let edited = ResourcePolicy {
            execution_provider: Some(Kvm),
            max_jobs: Some(4),
            capabilities: ["gpu".to_owned()].into(),
            ..filled.clone()
        };
        assert!(
            Scope::Project
                .denied_fields(Editor::Maintainer, &filled, &edited)
                .is_empty()
        );
        assert_eq!(
            Scope::Project.denied_fields(Editor::Maintainer, &edited, &filled),
            ["execution_provider"],
        );
    }
}
