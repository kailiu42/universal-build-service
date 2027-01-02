#![cfg(feature = "testing")]

mod common;

use common::{Fixture, assign, reply, resume};
use ubs_db::build::jobs::BuildJobState;
use ubs_db::testing::expire_build_job_lease;
use ubs_dispatcher::reaper;
use ubs_dispatcher::testing::{WORKER_BEARER, hello, offer};
use ubs_model::types::{ExecutionProviderPolicy, JobId, PackageFormat, ResourcePolicy};
use ubs_model::xml::BuildInfo;
use ubs_proto::execution::encode_offer;
use ubs_proto::worker::v1::{CancelMode, Hello, session_response::Message};

async fn enqueue(
    fixture: &Fixture,
    package: &str,
    recipe: &str,
    config: &str,
    check: &str,
) -> anyhow::Result<JobId> {
    fixture
        .jobs
        .enqueue_with_buildinfo(
            package,
            false,
            &format!(
                r#"<buildinfo project="Test" repository="standard" package="{package}">
                <arch>x86_64</arch><srcmd5>0123456789abcdef0123456789abcdef</srcmd5>
                <file>{recipe}</file><config>{config}</config>{check}
            </buildinfo>"#
            ),
        )
        .await
}

fn container(id: &str, format: PackageFormat) -> Hello {
    Hello {
        offers: vec![encode_offer(&offer("x86_64", format, false))],
        ..hello(id, 1)
    }
}

#[tokio::test]
async fn disabled_checks_need_no_extra_capability_in_any_native_format() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    fixture
        .jobs
        .set_policy(&ResourcePolicy {
            execution_provider: Some(ExecutionProviderPolicy::Auto),
            ..ResourcePolicy::default()
        })
        .await?;
    let replica = fixture.replica(None).await;
    for (package, recipe, config, format) in [
        ("rpm", "demo.spec", "Type: spec", PackageFormat::Rpm),
        ("debian", "demo.dsc", "Type: dsc", PackageFormat::Deb),
        (
            "arch",
            "PKGBUILD",
            "Preinstall: pacman",
            PackageFormat::Arch,
        ),
        (
            "alpine",
            "APKBUILD",
            "Preinstall: apk-tools\nRepotype: apk",
            PackageFormat::Apk,
        ),
    ] {
        let job = enqueue(&fixture, package, recipe, config, "<check>0</check>").await?;
        let (mut worker, _) = replica
            .connect(WORKER_BEARER, container(package, format))
            .await;
        let offer = assign(&mut worker).await;
        assert_eq!(offer.job_id, job.get().cast_unsigned());
        assert_eq!(offer.attempt, 1);
        let info = BuildInfo::from_job_xml(str::from_utf8(&offer.buildinfo)?)?;
        assert_eq!(info.check, Some(false));
    }

    drop(replica);
    fixture.close().await;
    Ok(())
}

#[tokio::test]
async fn the_highest_scoring_valid_job_wins_with_checks_disabled() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    let enabled = enqueue(
        &fixture,
        "enabled",
        "demo.spec",
        "Type: spec",
        "<check>1</check>",
    )
    .await?;
    let disabled = enqueue(
        &fixture,
        "disabled",
        "demo.spec",
        "Type: spec",
        "<check>0</check>",
    )
    .await?;
    let mut invalid = Vec::new();
    for (package, check) in [
        ("invalid-boolean", "<check>not-a-boolean</check>"),
        ("duplicate-check", "<check>1</check><check>0</check>"),
    ] {
        invalid.push(enqueue(&fixture, package, "demo.spec", "Type: spec", check).await?);
    }
    sqlx::query("UPDATE build_jobs SET dispatch_score = 100 WHERE id = $1")
        .bind(disabled.get())
        .execute(fixture.db().pool())
        .await?;
    for job in &invalid {
        sqlx::query("UPDATE build_jobs SET dispatch_score = 200 WHERE id = $1")
            .bind(job.get())
            .execute(fixture.db().pool())
            .await?;
    }
    let replica = fixture.replica(None).await;
    for (worker_id, expected, check) in [
        ("first-worker", disabled, false),
        ("second-worker", enabled, true),
    ] {
        let mut worker = replica.worker(worker_id, 1).await;
        let offer = assign(&mut worker).await;
        assert_eq!(offer.job_id, expected.get().cast_unsigned());
        assert_eq!(offer.attempt, 1);
        let info = BuildInfo::from_job_xml(str::from_utf8(&offer.buildinfo)?)?;
        assert_eq!(info.check, Some(check));
    }
    for job in invalid {
        let location = fixture.location(job).await;
        assert_eq!(location.state, BuildJobState::Scheduled);
        assert_eq!(location.job.attempt.get(), 0);
    }

    drop(replica);
    fixture.close().await;
    Ok(())
}

#[tokio::test]
async fn a_format_mismatch_cannot_offer_or_resume_a_disabled_job() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    fixture
        .jobs
        .set_policy(&ResourcePolicy {
            execution_provider: Some(ExecutionProviderPolicy::Auto),
            ..ResourcePolicy::default()
        })
        .await?;
    let debian = enqueue(
        &fixture,
        "debian",
        "demo.dsc",
        "Type: dsc",
        "<check>0</check>",
    )
    .await?;
    let rpm = enqueue(
        &fixture,
        "rpm",
        "demo.spec",
        "Type: spec",
        "<check>0</check>",
    )
    .await?;
    let replica = fixture.replica(None).await;

    // An RPM offer on the target architecture must not be combined with
    // the Debian format from a different supported architecture.
    let mut split = hello("split-offers", 1);
    split.buildarch.push("aarch64".into());
    split
        .offers
        .push(encode_offer(&offer("aarch64", PackageFormat::Deb, false)));
    let (mut rpm_only, _) = replica.connect(WORKER_BEARER, split).await;
    assert_eq!(
        assign(&mut rpm_only).await.job_id,
        rpm.get().cast_unsigned()
    );
    assert_eq!(
        fixture.location(debian).await.state,
        BuildJobState::Scheduled
    );
    assert_eq!(fixture.location(debian).await.job.attempt.get(), 0);

    let original_profile = container("original", PackageFormat::Deb);
    let (mut first, _) = replica
        .connect(WORKER_BEARER, original_profile.clone())
        .await;
    let original = assign(&mut first).await;
    assert_eq!(original.job_id, debian.get().cast_unsigned());
    let info = BuildInfo::from_job_xml(str::from_utf8(&original.buildinfo)?)?;
    assert_eq!(info.check, Some(false));

    let mut incompatible = hello("original", 1);
    incompatible.resume.push(resume(&original));
    let (mut rejected, _) = replica.connect(WORKER_BEARER, incompatible).await;
    let Message::CancelJob(cancel) = reply(&mut rejected).await else {
        panic!("an RPM-only worker cannot resume a Debian attempt");
    };
    assert_eq!(cancel.job_id, original.job_id);
    assert_eq!(cancel.attempt, original.attempt);
    assert_eq!(cancel.mode, CancelMode::Discard as i32);

    let mut compatible = original_profile;
    compatible.resume.push(resume(&original));
    let (mut successor, _) = replica.connect(WORKER_BEARER, compatible).await;
    let Message::LeaseRenewed(replacement) = reply(&mut successor).await else {
        panic!("a compatible worker must still be able to resume the original attempt");
    };
    assert_eq!(replacement.job_id, original.job_id);
    assert_eq!(replacement.attempt, original.attempt);
    assert_eq!(replacement.lease_id, original.lease_id + 1);

    drop((rpm_only, first, rejected, successor, replica));
    fixture.close().await;
    Ok(())
}

#[tokio::test]
async fn a_reaped_disabled_job_keeps_its_check_policy_on_reassignment() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    let id = enqueue(
        &fixture,
        "recoverable",
        "demo.spec",
        "Type: spec",
        "<check>0</check>",
    )
    .await?;
    let replica = fixture.replica(None).await;
    let mut first = replica.worker("original", 1).await;
    let original = assign(&mut first).await;
    assert_eq!(original.job_id, id.get().cast_unsigned());
    drop(first);

    assert!(expire_build_job_lease(fixture.db().pool(), id).await?);
    let (leader, fence) = fixture.elect_reaper("check-recovery").await;
    reaper::tick(&replica.gateway, &fence).await?;
    assert_eq!(fixture.location(id).await.state, BuildJobState::Scheduled);

    let mut successor = replica.worker("successor", 1).await;
    let replacement = assign(&mut successor).await;
    assert_eq!(replacement.job_id, original.job_id);
    assert_eq!(replacement.attempt, original.attempt + 1);
    assert!(replacement.lease_id > original.lease_id);
    let info = BuildInfo::from_job_xml(str::from_utf8(&replacement.buildinfo)?)?;
    assert_eq!(info.check, Some(false));

    drop((leader, successor, replica));
    fixture.close().await;
    Ok(())
}
