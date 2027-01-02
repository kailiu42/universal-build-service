#![no_main]

use std::io::Write;

use libfuzzer_sys::fuzz_target;
use tempfile::NamedTempFile;
use ubs_libsolv_sys::{DistType, PackageHeaderOptions, Pool};

fuzz_target!(|input: &[u8]| {
    let Some((&selector, bytes)) = input.split_first() else {
        return;
    };
    let (dist, suffix) = match selector % 4 {
        0 => (DistType::Rpm, ".rpm"),
        1 => (DistType::Deb, ".deb"),
        2 => (DistType::Arch, ".pkg.tar.zst"),
        _ => (DistType::Apk, ".apk"),
    };
    let mut file = NamedTempFile::with_suffix(suffix).expect("create package input file");
    file.write_all(bytes).expect("write package input");

    let mut pool = Pool::new(dist).expect("create pool");
    let repo = pool.add_repo("fuzz").expect("create repository");
    if let Ok(package) =
        pool.read_package_header(repo, file.path(), PackageHeaderOptions::default())
    {
        assert_eq!(
            pool.repo_solvables(repo).expect("read package IDs"),
            [package]
        );
    }
});
