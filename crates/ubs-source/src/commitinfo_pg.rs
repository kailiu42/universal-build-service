use crate as ubs_source;

#[path = "../tests/support/srcstore_pg.rs"]
mod srcstore_pg;
#[path = "../tests/support/mod.rs"]
mod support;

use axum::body::Body;
use ubs_model::types::{Rev, VRev};
use ubs_storage_client::v1::CommitTarget;

use crate::srcstore::SrcstoreState;

pub(crate) use srcstore_pg::Fixture;

impl Fixture {
    pub(crate) async fn start() -> Self {
        Self::start_with(SrcstoreState::with_ungated_spec_recipes).await
    }
}

#[tokio::test]
async fn autocommit_seeds_each_revision_from_its_own_recipe() {
    let fixture = Fixture::start().await;
    let project = fixture.project("CommitInfo-Autocommit", None).await;
    let package = fixture
        .package(&project, &"pkg".parse().expect("valid package name"))
        .await;

    for (spec, target, expected_rev) in [
        (
            b"Name: pkg\nVersion: 11\nRelease: 6\n".as_slice(),
            CommitTarget::Revision,
            Some(Rev::new(1)),
        ),
        (
            b"Name: pkg\nVersion: 12\nRelease: 8\n",
            CommitTarget::Upload,
            None,
        ),
        (
            b"Name: pkg\nVersion: 12\nRelease: 1\n",
            CommitTarget::Revision,
            Some(Rev::new(3)),
        ),
    ] {
        let entry = fixture
            .upload(
                &project,
                &package,
                "pkg.spec".parse().expect("valid spec filename"),
                Body::from(spec),
            )
            .await;
        let (revision, _) = fixture
            .commit(&project, &package, target, vec![entry])
            .await;
        assert_eq!(revision, expected_rev, "{target:?}: commit response");
    }

    let history = fixture.history(&package).await;
    let [initial, staged, current] = history.as_slice() else {
        panic!("expected three revisions, got {history:?}");
    };
    assert_eq!(
        [initial, staged, current].map(|row| (
            row.rev.get(),
            row.version.as_deref(),
            row.vrev.as_ref().map(VRev::as_str),
        )),
        [
            (1, Some("11"), Some("6")),
            (2, Some("12"), Some("8")),
            (3, Some("12"), Some("9")),
        ],
        "the final commit must increment the matching version in the autocommitted revision",
    );
    fixture.close().await;
}
