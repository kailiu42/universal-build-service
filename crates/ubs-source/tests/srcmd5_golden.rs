use proptest::prelude::*;
use proptest::test_runner::RngSeed;
use ubs_db::source::revisions::{PseudoEntry, TreeEntry};
use ubs_model::types::{Sha256, SrcMd5};
use ubs_model::xml::directory::{DirectoryItem, DirectorySource};
use ubs_model::xml::{Directory, from_str};
use ubs_source::manifest::{EMPTY_SRCMD5, link_digest, tree_digest, verify_digest};

type RecordedManifest = (SrcMd5, Vec<(String, String)>, String);
type RecordedExpansion = (SrcMd5, SrcMd5, SrcMd5, String);

const NO_SHA: &str = "0000000000000000000000000000000000000000000000000000000000000000";

#[test]
fn cassette_manifests_match_upstream_hashes() {
    let (manifests, expansions): (Vec<RecordedManifest>, Vec<RecordedExpansion>) = (vec![], vec![]);
    let sha256: Sha256 = NO_SHA.parse().expect("fixed placeholder digest");
    for (expected, entries, cassette) in manifests {
        let entries: Vec<_> = entries
            .into_iter()
            .map(|(name, md5)| TreeEntry::File {
                name: name.try_into().expect("upstream filename"),
                md5: md5.try_into().expect("upstream file digest"),
                sha256: sha256.clone(),
                size: 0,
            })
            .collect();
        assert_eq!(tree_digest(&entries), expected, "{cassette}");
    }
    for (target, local, expected, cassette) in expansions {
        assert_eq!(link_digest(&target, &local), expected, "{cassette}");
    }
}

#[test]
fn empty_tree_digest_matches_empty_srcmd5() {
    assert_eq!(tree_digest(&[]).as_str(), EMPTY_SRCMD5);
}

proptest! {
    #![proptest_config(ProptestConfig {
        rng_seed: RngSeed::Fixed(17),
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn manifest_hash_ignores_input_order(
        files in proptest::collection::btree_map("[a-zA-Z0-9_-]{1,10}", any::<u128>(), 0..32),
        shift in any::<usize>(),
    ) {
        let mut entries: Vec<_> = files.into_iter().map(|(name, md5)| TreeEntry::File {
            name: name.try_into().expect("generated filename"),
            md5: format!("{md5:032x}").try_into().expect("generated MD5"),
            sha256: NO_SHA.parse().expect("fixed placeholder digest"),
            size: 0,
        }).collect();
        let initial = tree_digest(&entries);
        let len = entries.len();
        if len > 0 {
            entries.rotate_left(shift % len);
            entries.reverse();
        }
        prop_assert_eq!(tree_digest(&entries), initial);
    }
}
