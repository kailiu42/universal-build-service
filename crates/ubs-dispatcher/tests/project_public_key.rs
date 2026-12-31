#![cfg(feature = "testing")]

mod common;

use anyhow::Context;
use common::{Fixture, Replica, assign};
use pgp::composed::{Deserializable, SignedPublicKey};
use pgp::types::KeyDetails;
use tonic::{Code, Status};
use ubs_db::build::jobs::{BuildJobRepository, NewBuildJob, PgBuildJobs};
use ubs_db::build::resolve_target;
use ubs_db::sign::{NewSigningKey, PgSigningKeys, SigningKeyRepository, WrappedSecret};
use ubs_db::source::meta::{ProjectMetaChildren, RepositorySpec};
use ubs_db::source::projects::{PgProjects, ProjectMetaSpec, ProjectRepository};
use ubs_db::testing::TestRedis;
use ubs_dispatcher::{
    Clock,
    testing::{WORKER_BEARER, hello, rpc_request},
};
use ubs_model::types::Prpa;
use ubs_proto::MAX_PROJECT_PUBLIC_KEY_ARMORED_BYTES;
use ubs_proto::worker::v1::{AssignJob, ExecutionClass, Hello, ProjectPublicKeyGetRequest};

fn worker_profile() -> Hello {
    Hello {
        execution_class: ExecutionClass::Kata.into(),
        ..hello("project-public-key-worker", 1)
    }
}

struct KeyFixture {
    name: &'static str,
    fingerprint: &'static str,
    armor: &'static str,
}

// GnuPG public exports of self-signed, non-expiring test keys.
const TARGET_KEY: KeyFixture = KeyFixture {
    name: "target",
    fingerprint: "8C0F31FA63A43166F46383101EDAE0AB4CED725A",
    armor: "-----BEGIN PGP PUBLIC KEY BLOCK-----

mDMEZ3SFgBYJKwYBBAHaRw8BAQdA0aKIKvnAHGevC5qI+NfD4NPuvFtXRG9rPVMe
1Gzg1Z+0KFVCUyBmaXh0dXJlIHRhcmdldCA8dGFyZ2V0QGV4YW1wbGUudGVzdD6I
kAQTFgoAOBYhBIwPMfpjpDFm9GODEB7a4KtM7XJaBQJndIWAAhsDBQsJCAcCBhUK
CQgLAgQWAgMBAh4BAheAAAoJEB7a4KtM7XJaRYIA/ROPMDiZLB7SNpqaKBATCWrA
b2vqih6X0BYNr1CfcIsIAQD9nPkf7lNiuzgr3TPIeTkzvv6z+ExjL6W41xZzmCkM
Bw==
=qDOD
-----END PGP PUBLIC KEY BLOCK-----
",
};

const ROTATED_KEY: KeyFixture = KeyFixture {
    name: "rotation",
    fingerprint: "52DB07FDBB59EB670BC5BA4E0E4AF3434E5CA52A",
    armor: "-----BEGIN PGP PUBLIC KEY BLOCK-----

mDMEZ3SFgBYJKwYBBAHaRw8BAQdAhGu9hsvRcOOS/aDBPEChY/MhuWIR5qf0T1Hp
4tR+weW0LFVCUyBmaXh0dXJlIHJvdGF0aW9uIDxyb3RhdGlvbkBleGFtcGxlLnRl
c3Q+iJAEExYKADgWIQRS2wf9u1nrZwvFuk4OSvNDTlylKgUCZ3SFgAIbAwULCQgH
AgYVCgkICwIEFgIDAQIeAQIXgAAKCRAOSvNDTlylKtwxAP0f5efg3EhzErmd+APa
zbHWg+95EjqYitl6FUaColTKmAD/QWAKsM0d+82vJMRsS3vUvQn1l6yo+jU3VlN8
T0StEQc=
=2U6a
-----END PGP PUBLIC KEY BLOCK-----
",
};

const NEAR_KEY: KeyFixture = KeyFixture {
    name: "near",
    fingerprint: "E4B447A0EF75F5CB1B9232B12F9FD09EB2BF42B9",
    armor: "-----BEGIN PGP PUBLIC KEY BLOCK-----

mDMEZ3SFgBYJKwYBBAHaRw8BAQdAYyvtuwcfMBvVrbXIXk7cWix2wMv2A1yq7sd5
EUeCi1S0JFVCUyBmaXh0dXJlIG5lYXIgPG5lYXJAZXhhbXBsZS50ZXN0PoiQBBMW
CgA4FiEE5LRHoO919csbkjKxL5/QnrK/QrkFAmd0hYACGwMFCwkIBwIGFQoJCAsC
BBYCAwECHgECF4AACgkQL5/QnrK/QrkEnAEAi+z1M4eYtau8NU3mfAuRdG+9IATW
pv/wB7x+wc9GAb8BAKcfVOYDcBo7NU8lauNBY8qM70XgAIXzQ40h7ZRkEaoJ
=uwc+
-----END PGP PUBLIC KEY BLOCK-----
",
};

const FAR_KEY: KeyFixture = KeyFixture {
    name: "far",
    fingerprint: "A047F1E3B1D8D018E6EDDF1EE6FC6EF185A0F4DD",
    armor: "-----BEGIN PGP PUBLIC KEY BLOCK-----

mDMEZ3SFgBYJKwYBBAHaRw8BAQdAf2soTdMSjyNZBKRtc895N2VG+vgh68zAakGe
b4aeJnC0IlVCUyBmaXh0dXJlIGZhciA8ZmFyQGV4YW1wbGUudGVzdD6IkAQTFgoA
OBYhBKBH8eOx2NAY5u3fHub8bvGFoPTdBQJndIWAAhsDBQsJCAcCBhUKCQgLAgQW
AgMBAh4BAheAAAoJEOb8bvGFoPTdq/kA/2f2/Z0j+dD6ffKdp5fChv2jDwIqk7HL
i+ZExAjFsopgAQDjTBz8egy6MpErHIJw4244VJR4Ys4MUmdGC9k7CeiVAg==
=wJCU
-----END PGP PUBLIC KEY BLOCK-----
",
};

const GLOBAL_KEY: KeyFixture = KeyFixture {
    name: "global",
    fingerprint: "2397D347E1066A901AF03984571B727E818CB561",
    armor: "-----BEGIN PGP PUBLIC KEY BLOCK-----

mDMEZ3SFgBYJKwYBBAHaRw8BAQdAhu5Ty7Z7mcsmH/Vu91kAY4j6iaA1PYggBExD
wicH77q0KFVCUyBmaXh0dXJlIGdsb2JhbCA8Z2xvYmFsQGV4YW1wbGUudGVzdD6I
kAQTFgoAOBYhBCOX00fhBmqQGvA5hFcbcn6BjLVhBQJndIWAAhsDBQsJCAcCBhUK
CQgLAgQWAgMBAh4BAheAAAoJEFcbcn6BjLVhejgBALzFxhOSY1ZN4jpuAeDb+kmd
gpfFtaZ9tSTcJChzjrasAP4pUFbuWdCLMjzWtXYtW/iaEv/t25dFafana0cc1MfC
CQ==
=0w4s
-----END PGP PUBLIC KEY BLOCK-----
",
};

const SOURCE_KEY: KeyFixture = KeyFixture {
    name: "source",
    fingerprint: "7470D9A4AA7385FD401949B38C10A8455B42B4F1",
    armor: "-----BEGIN PGP PUBLIC KEY BLOCK-----

mDMEZ3SFgBYJKwYBBAHaRw8BAQdA6FYBKXWIjtT+/t20C9/i+Gl1aB1O7TXtL0C/
u1eeBaO0KFVCUyBmaXh0dXJlIHNvdXJjZSA8c291cmNlQGV4YW1wbGUudGVzdD6I
kAQTFgoAOBYhBHRw2aSqc4X9QBlJs4wQqEVbQrTxBQJndIWAAhsDBQsJCAcCBhUK
CQgLAgQWAgMBAh4BAheAAAoJEIwQqEVbQrTxcFIA/0a2NB3/JdsSEt/8JsBMMjD7
xMYTNjVgUHlsqgyYObSeAP4/upFlyKiZpT5ZkWD99ckIvhqGboUdekMhXgs2lB+z
Dg==
=f/FE
-----END PGP PUBLIC KEY BLOCK-----
",
};

impl KeyFixture {
    async fn install(
        &self,
        fixture: &Fixture,
        project_id: Option<i64>,
        armor: &str,
    ) -> anyhow::Result<i64> {
        let mut tx = fixture.db().pool().begin().await?;
        let user_id = format!("UBS fixture {0} <{0}@example.test>", self.name);
        let row = PgSigningKeys
            .create_or_replace(
                &mut tx,
                project_id,
                &NewSigningKey {
                    fingerprint: self.fingerprint,
                    algorithm: "EdDSA",
                    key_size: 255,
                    user_id: &user_id,
                    public_key: armor,
                    ssl_certificate: None,
                    expires_at: None,
                },
                &WrappedSecret::new("fixture-kek".into(), b"wrapped fixture key".to_vec()),
            )
            .await?;
        tx.commit().await?;
        Ok(row.id)
    }
}

struct LinkedProjects {
    target: i64,
    near: i64,
    far: i64,
    source: i64,
}

async fn seed_linked_target(fixture: &Fixture) -> anyhow::Result<LinkedProjects> {
    let prpa: Prpa = "Test:Near:Target/standard/x86_64".parse()?;
    let mut tx = fixture.db().pool().begin().await?;
    let far = PgProjects
        .get_by_name(&mut tx, &"Test".parse()?)
        .await?
        .context("fixture root project not found")?;
    let near = PgProjects.create(&mut tx, &"Test:Near".parse()?).await?;
    let project = PgProjects.create(&mut tx, prpa.project()).await?;
    let source = PgProjects.create(&mut tx, &"Source".parse()?).await?;
    PgProjects
        .replace_meta(
            &mut tx,
            project.id,
            &ProjectMetaSpec {
                children: ProjectMetaChildren {
                    repositories: vec![RepositorySpec {
                        name: prpa.repository().clone(),
                        rebuild: None,
                        block: None,
                        linked_build: None,
                        paths: Vec::new(),
                        architectures: vec![prpa.arch().clone()],
                    }],
                    ..ProjectMetaChildren::default()
                },
                ..ProjectMetaSpec::default()
            },
        )
        .await?;
    let target = resolve_target(&mut tx, &prpa)
        .await?
        .context("fixture target not found")?;
    let srcmd5 = "0123456789abcdef0123456789abcdef";
    let buildinfo = format!(
        r#"<buildinfo project="Test:Near:Target" repository="standard" package="linked"><project>Source</project><arch>x86_64</arch><srcmd5>{srcmd5}</srcmd5><file>linked.spec</file></buildinfo>"#
    );
    PgBuildJobs
        .create(
            &mut tx,
            &fixture.jobs.epoch,
            NewBuildJob {
                recipe_type: None,
                recipe_max_jobs: None,
                target: &target,
                package_name: &"linked".parse()?,
                job_name: "linked",
                srcmd5: &srcmd5.parse()?,
                verifymd5: None,
                meta: "abc\n",
                meta_md5: &"900150983cd24fb0d6963f7d28e17f72".parse()?,
                rev: None,
                versrel: "1-1",
                bcnt: 1,
                reason: None,
                buildinfo: &buildinfo,
                sign: false,
                dispatch_score: 0.0,
            },
        )
        .await?;
    tx.commit().await?;
    Ok(LinkedProjects {
        target: project.id,
        near: near.id,
        far: far.id,
        source: source.id,
    })
}

async fn public_key(replica: &Replica, job: &AssignJob) -> Result<Vec<u8>, Status> {
    let body = ProjectPublicKeyGetRequest {
        job_id: job.job_id,
        attempt: job.attempt,
    };
    let request = rpc_request(body, WORKER_BEARER, Some(&job.capability_token))
        .expect("valid gRPC metadata fixture");
    let response = replica.project_public_key().get(request).await?;
    Ok(response.into_inner().public_key_armored)
}

async fn expect_key(
    replica: &Replica,
    job: &AssignJob,
    expected: &KeyFixture,
) -> anyhow::Result<()> {
    let armor = public_key(replica, job).await?;
    let (cert, _) = SignedPublicKey::from_armor_single(armor.as_slice())?;
    assert_eq!(
        hex::encode_upper(cert.fingerprint().as_bytes()),
        expected.fingerprint,
        "expected the {} key",
        expected.name
    );
    cert.verify_bindings()?;
    Ok(())
}

async fn retire_project_key(fixture: &Fixture, project_id: i64) -> anyhow::Result<()> {
    let mut tx = fixture.db().pool().begin().await?;
    PgSigningKeys
        .retire_project_key(&mut tx, project_id)
        .await?
        .context("fixture project key to retire")?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn follows_the_target_hierarchy_and_reads_rotation_on_the_same_lease() -> anyhow::Result<()> {
    let (fixture, redis) = tokio::join!(Fixture::start(), TestRedis::start());
    let projects = seed_linked_target(&fixture).await?;
    SOURCE_KEY
        .install(&fixture, Some(projects.source), SOURCE_KEY.armor)
        .await?;
    let replica = fixture.replica(Some(redis.redis().clone())).await;
    let (mut worker, _) = replica.connect(WORKER_BEARER, worker_profile()).await;
    let job = assign(&mut worker).await;

    let missing = public_key(&replica, &job)
        .await
        .expect_err("the linked source key is not a fallback for the build target");
    assert_eq!(missing.code(), Code::NotFound);

    let global_id = GLOBAL_KEY.install(&fixture, None, GLOBAL_KEY.armor).await?;
    for (project_id, key) in [
        (projects.far, &FAR_KEY),
        (projects.near, &NEAR_KEY),
        (projects.target, &TARGET_KEY),
    ] {
        key.install(&fixture, Some(project_id), key.armor).await?;
    }
    expect_key(&replica, &job, &TARGET_KEY).await?;

    ROTATED_KEY
        .install(&fixture, Some(projects.target), ROTATED_KEY.armor)
        .await?;
    expect_key(&replica, &job, &ROTATED_KEY).await?;

    for (project_id, next) in [
        (projects.target, &NEAR_KEY),
        (projects.near, &FAR_KEY),
        (projects.far, &GLOBAL_KEY),
    ] {
        retire_project_key(&fixture, project_id).await?;
        expect_key(&replica, &job, next).await?;
    }

    // There is no global retirement API. Remove just the seeded global row.
    sqlx::query("DELETE FROM signing_keys WHERE id = $1")
        .bind(global_id)
        .execute(fixture.db().pool())
        .await?;
    let missing = public_key(&replica, &job)
        .await
        .expect_err("all target scopes and the global fallback are now missing");
    assert_eq!(missing.code(), Code::NotFound);

    drop((worker, replica));
    redis.close().await;
    fixture.close().await;
    Ok(())
}

#[tokio::test]
async fn rejects_invalid_and_oversize_selected_armor_without_ancestor_fallback()
-> anyhow::Result<()> {
    let (fixture, redis) = tokio::join!(Fixture::start(), TestRedis::start());
    let projects = seed_linked_target(&fixture).await?;
    NEAR_KEY
        .install(&fixture, Some(projects.near), NEAR_KEY.armor)
        .await?;
    let replica = fixture.replica(Some(redis.redis().clone())).await;
    let (mut worker, _) = replica.connect(WORKER_BEARER, worker_profile()).await;
    let job = assign(&mut worker).await;
    expect_key(&replica, &job, &NEAR_KEY).await?;

    // Inflate the armor header without modifying the signed OpenPGP packets.
    let prefix = "\nComment: ";
    let padding = "x"
        .repeat(MAX_PROJECT_PUBLIC_KEY_ARMORED_BYTES + 1 - TARGET_KEY.armor.len() - prefix.len());
    let oversize = TARGET_KEY
        .armor
        .replacen("\n\n", &format!("{prefix}{padding}\n\n"), 1);
    for (description, armor) in [
        ("invalid", "not an OpenPGP public key"),
        ("oversize", oversize.as_str()),
    ] {
        TARGET_KEY
            .install(&fixture, Some(projects.target), armor)
            .await?;
        let error = public_key(&replica, &job)
            .await
            .expect_err("a bad selected row must not be served or fall back to its ancestor");
        assert_eq!(error.code(), Code::Internal, "{description} selected row");
    }

    let expired = TARGET_KEY
        .install(&fixture, Some(projects.target), TARGET_KEY.armor)
        .await?;
    sqlx::query("UPDATE signing_keys SET expires_at = $1 WHERE id = $2")
        .bind(fixture.clock.now())
        .bind(expired)
        .execute(fixture.db().pool())
        .await?;
    let error = public_key(&replica, &job)
        .await
        .expect_err("valid armor does not override an expired database row");
    assert_eq!(error.code(), Code::Internal);

    retire_project_key(&fixture, projects.target).await?;
    expect_key(&replica, &job, &NEAR_KEY).await?;

    drop((worker, replica));
    redis.close().await;
    fixture.close().await;
    Ok(())
}
