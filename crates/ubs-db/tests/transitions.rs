#![cfg(feature = "testing")]

use std::collections::BTreeSet;

use sqlx::PgPool;
use ubs_db::build::jobs::BuildJobState;
use ubs_db::publish::PublishState;
use ubs_db::sign::SignTaskState;
use ubs_db::testing::TestDb;
use ubs_db::transitions::StateMachine;

#[tokio::test]
async fn state_sets_match_the_live_postgres_check_constraints() {
    let db = TestDb::start().await;
    let pool = db.db().pool();
    check_states::<BuildJobState>(pool).await;
    check_states::<SignTaskState>(pool).await;
    check_states::<PublishState>(pool).await;
    db.close().await;
}

async fn check_states<S: StateMachine>(pool: &PgPool) {
    let constraint = format!("{}_state_check", S::MACHINE);
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT literal[1]
         FROM pg_constraint AS c
         CROSS JOIN LATERAL regexp_matches(pg_get_constraintdef(c.oid), '''([^'']+)''', 'g') AS literal
         WHERE c.conrelid = to_regclass($1) AND c.conname = $2 AND c.contype = 'c'",
    )
    .bind(S::MACHINE)
    .bind(constraint)
    .fetch_all(pool)
    .await
    .expect("read persisted state CHECK constraint");
    assert_eq!(
        names.iter().map(String::as_str).collect::<BTreeSet<_>>(),
        S::STATES.iter().map(|state| state.as_str()).collect(),
        "{} accepted state names",
        S::MACHINE
    );
}
