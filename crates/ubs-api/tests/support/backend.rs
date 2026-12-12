use std::sync::Arc;

use ubs_backend::source::BackendSourceService;
use ubs_db::testing::TestDb;

pub fn sources(db: &TestDb) -> Arc<BackendSourceService> {
    Arc::new(BackendSourceService::connect(db.db().clone(), "unused").expect("source client"))
}
