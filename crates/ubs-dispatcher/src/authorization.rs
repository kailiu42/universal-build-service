//! Local deployment authorization, independent of the worker's OIDC role.

use std::collections::BTreeMap;

use tonic::Status;
use ubs_config::components::{FixedPackageResources, WorkerAuthorization};
use ubs_db::{build::policies, pool::Db};
use ubs_proto::execution::{RESERVED_WORKLOAD_LABELS, is_reserved_workload_label, offer_digest};

use crate::{Gateway, matching::SessionProfile};

#[derive(Clone, Copy)]
pub(crate) enum Mode {
    Configured,
    #[cfg(feature = "testing")]
    Fixture,
}

pub(crate) async fn preflight(
    db: &Db,
    workers: &BTreeMap<String, WorkerAuthorization>,
) -> anyhow::Result<()> {
    for (id, entry) in workers {
        anyhow::ensure!(
            !entry
                .policy_labels
                .iter()
                .any(|label| is_reserved_workload_label(label)),
            "dispatcher.workers.{id} contains a retired routing label"
        );
    }
    let mut conn = db.pool().acquire().await?;
    if let Some(label) = policies::capability_in_use(&mut conn, RESERVED_WORKLOAD_LABELS).await? {
        anyhow::bail!(
            "active resource policy still requires retired routing label {label}; aborting revision 4 cutover"
        );
    }
    Ok(())
}

pub(crate) fn authorize(
    gateway: &Gateway,
    subject: &str,
    profile: &SessionProfile,
) -> Result<(), Status> {
    let configured = gateway.0.settings.workers.get(&profile.worker_id);
    let approved = match gateway.0.authorization {
        Mode::Configured => configured.is_some_and(|entry| permits(entry, subject, profile)),
        #[cfg(feature = "testing")]
        Mode::Fixture => true,
    };
    if approved {
        Ok(())
    } else {
        Err(Status::permission_denied(
            "worker identity or execution profile is not authorized for this deployment",
        ))
    }
}

pub(crate) fn fixed_package_resources(
    gateway: &Gateway,
    worker: &str,
) -> Option<FixedPackageResources> {
    gateway
        .0
        .settings
        .workers
        .get(worker)
        .and_then(|entry| entry.fixed_package_resources)
}

fn permits(entry: &WorkerAuthorization, subject: &str, profile: &SessionProfile) -> bool {
    let execution = &profile.execution;
    entry.subject == subject
        && entry.pool == profile.pool
        && entry.provider == execution.provider()
        && entry.execution_class == execution.execution_class()
        && &entry.host_arch == execution.host_arch()
        && profile.capabilities.is_subset(&entry.policy_labels)
        && execution
            .build_arches()
            .iter()
            .all(|arch| execution.offers().iter().any(|offer| &offer.arch == arch))
        && execution.offers().iter().all(|offer| {
            let digest = hex::encode(offer_digest(offer));
            entry.offer_digests.contains(digest.as_str())
        })
}

#[cfg(all(test, feature = "testing"))]
mod tests {
    use serde_json::json;
    use ubs_db::testing::TestDb;
    use ubs_model::types::{DiskClass, IsolationPolicy, PackageFormat, ResourcePolicy};
    use ubs_proto::execution::encode_offer;

    use crate::{
        matching::session_profile,
        testing::{JobFixture, hello, offer},
    };

    use super::*;

    #[test]
    fn authorizes_only_the_enrolled_subject_pool_class_and_full_offer() {
        let mut hello = hello("enrolled", 1);
        let mut rpm = offer("x86_64", PackageFormat::Rpm, false);
        let enrollment: WorkerAuthorization = serde_json::from_value(json!({
            "subject": "enrolled-subject",
            "pool": hello.pool,
            "provider": "kubernetes",
            "execution_class": "container",
            "host_arch": "x86_64",
            "offer_digests": [hex::encode(offer_digest(&rpm))],
            "policy_labels": ["trusted"],
        }))
        .expect("valid enrollment");
        hello.capabilities.push("trusted".into());
        let profile = session_profile(&hello).expect("valid profile");
        assert!(permits(&enrollment, "enrolled-subject", &profile));
        assert!(!permits(&enrollment, "someone-else", &profile));

        let mut changed = hello.clone();
        changed.pool = "other".into();
        let profile = session_profile(&changed).expect("valid but unauthorized pool");
        assert!(!permits(&enrollment, "enrolled-subject", &profile));

        changed = hello.clone();
        changed.execution_class = ubs_proto::worker::v1::ExecutionClass::Kata.into();
        let profile = session_profile(&changed).expect("valid but unauthorized class");
        assert!(!permits(&enrollment, "enrolled-subject", &profile));

        changed = hello.clone();
        changed.capabilities.push("self-authorized".into());
        let profile = session_profile(&changed).expect("valid but unauthorized label");
        assert!(!permits(&enrollment, "enrolled-subject", &profile));

        rpm.disk_classes = vec![DiskClass::Fixed { bytes: 4096 }];
        hello.offers = vec![encode_offer(&rpm)];
        let profile = session_profile(&hello).expect("valid variant with same profile digest");
        assert!(!permits(&enrollment, "enrolled-subject", &profile));
    }

    #[tokio::test]
    async fn live_policy_with_a_retired_constraint_blocks_cutover() -> anyhow::Result<()> {
        let test = TestDb::start().await;
        let fixture = JobFixture::seed(test.db()).await?;
        let mut tx = test.db().pool().begin().await?;
        policies::register_capability(&mut tx, "native-kvm-rpm-v1").await?;
        tx.commit().await?;
        preflight(test.db(), &BTreeMap::new()).await?;

        fixture
            .set_policy(&ResourcePolicy {
                isolation_policy: Some(IsolationPolicy::Kvm),
                capabilities: ["native-kvm-rpm-v1".into()].into(),
                ..ResourcePolicy::default()
            })
            .await?;
        let error = preflight(test.db(), &BTreeMap::new())
            .await
            .expect_err("cutover must retain the resource-policy restriction");
        assert!(error.to_string().contains("native-kvm-rpm-v1"));
        drop(fixture);
        test.close().await;
        Ok(())
    }
}
