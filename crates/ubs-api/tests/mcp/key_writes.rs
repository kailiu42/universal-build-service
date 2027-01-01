#[path = "../support/signing.rs"]
#[allow(
    dead_code,
    reason = "shared signing fixture; scenarios use different helpers"
)]
mod signing;

use signing::{Call, FakeProjectKeys};
use ubs_backend::{KeyOwner, ProjectKey, PublicKeyInfo};

use super::*;

const ARMOR: &str = "fixture-public-key";
const EXPIRY: u64 = 2_000_000_000;

fn key(owner: &str, fingerprint: &str, expiry: u64) -> ProjectKey {
    ProjectKey {
        owner: KeyOwner::Project(owner.parse().expect("key owner")),
        armored: ARMOR.to_owned(),
        info: PublicKeyInfo {
            algo: "RSA".to_owned(),
            keysize: 2048,
            keyid: fingerprint.to_owned(),
            fingerprint: fingerprint.to_owned(),
            userid: owner.to_owned(),
            expires: Some(expiry),
        },
    }
}

async fn fixture() -> (Fixture, Arc<FakeProjectKeys>, Client) {
    let keys = Arc::new(FakeProjectKeys::new(key("Keys", "BB22", EXPIRY)));
    let fixture = Fixture::start_on(TestDb::start().await, true, None, |api, _| {
        api.with_signing_keys(keys.clone())
    })
    .await;
    let client = fixture.tls.client(Some(fixture.tls.identity()));
    (fixture, keys, client)
}

async fn write(fixture: &Fixture, client: &Client, action: &str, args: Value) -> Response {
    client
        .post(format!(
            "{}/internal/mcp/v1/rw/write/ubs_key_write/{action}",
            fixture.url
        ))
        .bearer_auth(fixture.token(json!(MCP_AUDIENCE)))
        .json(&args)
        .send()
        .await
        .expect("key write response")
}

async fn data(reply: Response, status: StatusCode) -> Value {
    assert_eq!(reply.status(), status);
    reply.json::<Value>().await.expect("key write envelope")["data"].take()
}

#[tokio::test]
async fn direct_key_retirement_uses_the_project_key_after_xml_rotation() {
    let (fixture, keys, client) = fixture().await;
    fixture
        .put_project_as_admin(
            "/source/Keys/_meta",
            r#"<project><person userid="alice" role="maintainer"/></project>"#,
        )
        .await;
    fixture
        .put_project_as_admin("/source/Keys:Child/_meta", "<project/>")
        .await;
    keys.insert(key("Keys:Child", "AA11", EXPIRY));

    let rotated = fixture
        .public_source(Method::POST, "/source/Keys:Child?cmd=createkey", "")
        .await;
    assert_eq!(rotated.status(), StatusCode::OK);
    let retired = write(
        &fixture,
        &client,
        "delete_project_key",
        json!({"project":"Keys:Child"}),
    )
    .await;
    assert_eq!(data(retired, StatusCode::OK).await["outcome"], "committed");
    let writes: Vec<_> = keys
        .take_calls()
        .into_iter()
        .filter(|call| !matches!(call, Call::Lookup(_)))
        .collect();
    let child: ubs_model::types::ProjectName = "Keys:Child".parse().expect("child project");
    assert_eq!(
        writes,
        [Call::CreateKey(child.clone(), None), Call::DeleteKey(child)]
    );
}

#[tokio::test]
async fn key_creation_holds_the_ancestor_lock_and_ui_extension_uses_the_child_key() {
    let (fixture, keys, client) = fixture().await;
    fixture
        .put_project_as_admin(
            "/source/Keys/_meta",
            r#"<project><person userid="alice" role="maintainer"/></project>"#,
        )
        .await;
    fixture
        .put_project_as_admin("/source/Keys:Child/_meta", "<project/>")
        .await;
    keys.insert(key("Keys", "AA11", EXPIRY));
    let args = json!({"project":"Keys:Child"});
    let pool = fixture.db.db().pool();
    let mut gate = pool.begin().await.expect("begin ancestor metadata gate");
    ubs_db::advisory::xact_lock(&mut gate, "source-meta", "Keys")
        .await
        .expect("hold ancestor metadata lock");
    let blocker: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *gate)
        .await
        .expect("get gate backend PID");
    let mut pending = std::pin::pin!(write(&fixture, &client, "create_key", args.clone()));
    let blocked = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory'
                 AND NOT granted AND $1 = ANY(pg_blocking_pids(pid)))",
            )
            .bind(blocker)
            .fetch_one(pool)
            .await
            .expect("inspect ancestor metadata lock waiters");
            if waiting {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    tokio::select! {
        result = blocked => result.expect("key creation reached the ancestor lock"),
        reply = &mut pending => panic!("created without waiting for the ancestor lock: {reply:?}"),
    }
    keys.insert(key("Keys", "AA11", EXPIRY + 7200));
    gate.commit().await.expect("release ancestor metadata lock");
    assert_eq!(
        data(pending.await, StatusCode::OK).await["outcome"],
        "committed"
    );
    let child = "Keys:Child".parse().expect("child project");
    assert_eq!(
        keys.take_calls()
            .into_iter()
            .filter(|call| !matches!(call, Call::Lookup(_)))
            .collect::<Vec<_>>(),
        [Call::CreateKey(child, None)]
    );
    let args = json!({"project":"Keys:Child","body":r#"{"action":"extend","days":7}"#});
    let action = "change_project_key";
    assert_eq!(
        data(write(&fixture, &client, action, args).await, StatusCode::OK).await["outcome"],
        "committed"
    );
    assert_eq!(
        keys.take_calls()
            .into_iter()
            .filter(|call| !matches!(call, Call::Lookup(_)))
            .collect::<Vec<_>>(),
        [Call::ExtendKey(
            "Keys:Child".parse().expect("child project"),
            Some(7)
        )]
    );
}

#[tokio::test]
async fn key_actions_preserve_project_and_ancestor_permissions() {
    let (fixture, keys, client) = fixture().await;
    fixture
        .put_project_as_admin("/source/Keys/_meta", "<project/>")
        .await;
    fixture
        .put_project_as_admin(
            "/source/Keys:Child/_meta",
            r#"<project><person userid="alice" role="maintainer"/></project>"#,
        )
        .await;
    keys.insert(key("Keys", "AA11", EXPIRY));
    keys.insert(key("Keys:Child", "BB22", EXPIRY));
    let actions = [
        ("create_key", json!({})),
        ("extend_key", json!({"days":"3"})),
        (
            "change_project_key",
            json!({"body":r#"{"action":"create"}"#}),
        ),
        ("delete_pubkey", json!({})),
        ("delete_project_key", json!({})),
    ];
    for (action, extras) in &actions {
        let mut args = extras.clone();
        args["project"] = json!("Keys");
        assert_eq!(
            write(&fixture, &client, action, args).await.status(),
            StatusCode::FORBIDDEN,
            "{action} as an unrelated user"
        );

        let mut args = extras.clone();
        args["project"] = json!("Keys:Child");
        let reply = write(&fixture, &client, action, args).await;
        if action.starts_with("delete") {
            assert_eq!(
                reply.status(),
                StatusCode::FORBIDDEN,
                "{action} as the target maintainer"
            );
        } else {
            assert_eq!(data(reply, StatusCode::OK).await["outcome"], "committed");
        }
    }

    fixture.set_roles(&[GlobalRole::Admin]).await;
    for (action, mut args) in actions {
        args["project"] = json!("Keys");
        let reply = write(&fixture, &client, action, args).await;
        let result = data(reply, StatusCode::OK).await;
        assert_eq!(result["outcome"], "committed", "{action} as admin");
    }
}
