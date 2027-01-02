#![no_main]

use libfuzzer_sys::fuzz_target;
use ubs_libsolv_sys::{DistType, Pool};

fuzz_target!(|bytes: &[u8]| {
    let mut source = Pool::new(DistType::Rpm).expect("create source pool");
    let Ok(repo) = source.read_solv("fuzz", bytes) else {
        return;
    };
    let count = source.repo_solvable_count(repo).expect("count packages");
    let roundtrip = source
        .write_solv(repo)
        .expect("serialize parsed repository");

    let mut sink = Pool::new(DistType::Rpm).expect("create sink pool");
    let restored = sink
        .read_solv("fuzz", &roundtrip)
        .expect("reopen emitted solv");
    assert_eq!(
        count,
        sink.repo_solvable_count(restored)
            .expect("count restored packages")
    );
});
