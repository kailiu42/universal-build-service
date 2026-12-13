mod support;

use ubs_model::xml;
use ubs_model::xml::binary::BinaryList;
use ubs_model::xml::history::{BuildHistory, JobHistList};
use ubs_model::xml::keyinfo::KeyInfo;
use ubs_model::xml::result::{BuildStatus, ResultEntry, ResultList};
use ubs_model::xml::worker::{IdleWorker, WorkerDaemon, WorkerPartition, WorkerStatus};
use ubs_model::xml::{BuildRepoStatus, PublishedPath, PublishedRepoStatus, WireValue};

use support::{Schema, assert_contract};

const RESULT_SCHEMA: Option<Schema> = Some(Schema::Rng("buildresult.rng"));
const BINARY_LIST: &str = include_str!("data/ubs/binarylist.xml");
const MASKED_WORKER_STATUS: &str = include_str!("data/ubs/workerstatus-hidden.xml");

#[test]
fn build_results() {
    assert_contract::<ResultList>(include_str!("data/ubs/resultlist-views.xml"), RESULT_SCHEMA);
    assert_contract::<ResultList>(include_str!("data/ubs/resultlist-backend.xml"), None);
}

#[test]
fn package_build_status() {
    assert_contract::<BuildStatus>(
        r#"<status package="demo" code="succeeded"><details>ok</details></status>"#,
        Some(Schema::Rng("buildstatus.rng")),
    );
}

#[test]
fn published_path() {
    for input in [
        include_str!("data/ubs/publishedpath.xml"),
        include_str!("data/ubs/publishedpath-path-only.xml"),
    ] {
        assert_contract::<PublishedPath>(input, None);
    }
}

#[test]
fn published_repo_status() {
    for input in [
        include_str!("data/ubs/published-repo-status.xml"),
        include_str!("data/ubs/published-repo-status-unknown.xml"),
    ] {
        assert_contract::<PublishedRepoStatus>(input, None);
    }
}

#[test]
fn build_repo_status() {
    for input in [
        include_str!("data/ubs/build-repo-status.xml"),
        include_str!("data/ubs/build-repo-status-finished.xml"),
    ] {
        assert_contract::<BuildRepoStatus>(input, None);
    }
}

#[test]
fn binary_list_retains_large_empty_and_missing_metadata() {
    assert_contract::<BinaryList>(BINARY_LIST, None);
    let list = xml::from_str::<BinaryList>(BINARY_LIST).expect("binary metadata must decode");
    let [image, remote, missing] = list.binaries.as_slice() else {
        panic!("expected the image, remote package, and missing package");
    };
    assert_eq!(image.size, Some(WireValue::Value(5_368_709_120)));
    assert_eq!(remote.size, Some(WireValue::Empty));
    assert_eq!(remote.mtime, Some(WireValue::Empty));
    assert_eq!(missing.size, Some(WireValue::Value(0)));
    assert_eq!(missing.mtime, None);
}

#[test]
fn build_history() {
    assert_contract::<BuildHistory>(include_str!("data/ubs/buildhistory-duration.xml"), None);
}

#[test]
fn job_history() {
    assert_contract::<JobHistList>(include_str!("data/ubs/jobhistlist-project.xml"), None);
}

#[test]
fn worker_status() {
    for input in [
        include_str!("data/ubs/workerstatus-backend.xml"),
        MASKED_WORKER_STATUS,
    ] {
        assert_contract::<WorkerStatus>(input, None);
    }
}

#[test]
fn hide_building_worker_matches_upstream_xml() {
    let input = r#"<workerstatus clients="2">
  <building workerid="w:1" hostarch="x86_64" project="private" repository="standard" package="hammer:tests" arch="x86_64" starttime="1"/>
  <building workerid="w:2" hostarch="x86_64" project="tools" repository="standard" package="hammer" arch="aarch64" starttime="2"/>
</workerstatus>"#;
    let mut status: WorkerStatus = xml::from_str(input).expect("visible workers must decode");

    status.building[0].hide();

    assert_eq!(
        xml::to_string(&status).expect("masked worker status must encode"),
        MASKED_WORKER_STATUS
    );
}

#[test]
fn ubs_worker_status_uses_one_unnamed_partition_and_omits_worker_address() {
    let status = WorkerStatus {
        clients: Some(1),
        idle: vec![IdleWorker {
            uri: None,
            worker_id: "worker:1".to_owned(),
            host_arch: "x86_64".parse().expect("x86_64 is a host architecture"),
        }],
        partitions: vec![WorkerPartition {
            name: None,
            daemons: vec![WorkerDaemon {
                kind: "scheduler".to_owned(),
                arch: Some("x86_64".parse().expect("x86_64 is a target architecture")),
                state: "running".to_owned(),
                start_time: None,
                queue: None,
            }],
        }],
        ..WorkerStatus::default()
    };
    assert_eq!(
        xml::to_string(&status).expect("D13/B7 status must encode"),
        concat!(
            "<workerstatus clients=\"1\">\n",
            "  <idle workerid=\"worker:1\" hostarch=\"x86_64\"/>\n",
            "  <partition>\n",
            "    <daemon type=\"scheduler\" arch=\"x86_64\" state=\"running\"/>\n",
            "  </partition>\n",
            "</workerstatus>\n",
        ),
    );
}

#[test]
fn key_info() {
    for input in [
        r#"<keyinfo project="demo"/>"#,
        include_str!("data/ubs/keyinfo-certificate.xml"),
    ] {
        assert_contract::<KeyInfo>(input, None);
    }
}

#[test]
fn future_result_view_does_not_hide_known_siblings() {
    let input = concat!(
        r#"<resultlist><result project="tools" repository="standard" arch="x86_64">"#,
        r#"<future description="new view"><nested/></future>"#,
        r#"<status package="hammer" code="succeeded"/>"#,
        "</result></resultlist>",
    );
    let loose = xml::from_str::<ResultList>(input).expect("unknown view must be ignored");
    assert!(
        matches!(
            loose.results[0].entries.as_slice(),
            [ResultEntry::Status(_)]
        ),
        "loose parsing must retain the status without exposing unknown views",
    );
    assert!(
        matches!(
            xml::from_str_strict::<ResultList>(input),
            Err(xml::XmlError::Unsupported { .. }),
        ),
        "strict parsing must report an unsupported result view",
    );
}

#[test]
fn build_status_escapes_legacy_controls() {
    let status = BuildStatus {
        legacy_error: Some("first\u{1}second".to_owned()),
        details: vec!["last\u{b}result".to_owned()],
        ..BuildStatus::default()
    };
    let output = xml::to_string(&status).expect("status must encode with OBS control references");
    assert!(
        output.contains(r#"error="first&amp;#x1;second""#),
        "{output}"
    );
    assert!(
        output.contains("<details>last&amp;#xb;result</details>"),
        "{output}"
    );
}
