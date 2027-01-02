use std::path::Path;

use ubs_libsolv_sys::{
    Checksum, DependencyKind, DistType, MetadataEntry, MetadataKey, MetadataValue,
    PackageChecksumKind, PackageHeaderOptions, Pool, SolvableFields, SysError,
};

#[test]
#[cfg_attr(miri, ignore)]
fn real_package_headers() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let cases = [
        (
            DistType::Rpm,
            fixtures.join("libz1-1.3.1-3.3.x86_64.rpm"),
            "libz1",
            "x86_64",
            "1.3.1-3.3",
        ),
        (
            DistType::Deb,
            fixtures.join("zlib1g_1.2.13.dfsg-1_amd64.deb"),
            "zlib1g",
            "amd64",
            "1:1.2.13.dfsg-1",
        ),
        (
            DistType::Arch,
            fixtures.join("zlib-1.3.1-2-x86_64.pkg.tar.zst"),
            "zlib",
            "x86_64",
            "1:1.3.1-2",
        ),
        (
            DistType::Apk,
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../testdata/solver/corpus/busybox-binsh-1.37.0-r24.apk"),
            "busybox-binsh",
            "noarch",
            "1.37.0-r24",
        ),
    ];
    for (dist_type, path, name, arch, evr) in cases {
        let mut pool = Pool::new(dist_type).unwrap();
        let repo = pool.add_repo("packages").unwrap();
        let id = pool
            .read_package_header(
                repo,
                &path,
                PackageHeaderOptions {
                    pkgid: true,
                    hdrid: matches!(dist_type, DistType::Rpm | DistType::Apk),
                    no_filelist: true,
                    no_rpmlib_reqs: dist_type == DistType::Rpm,
                },
            )
            .unwrap();
        let fields = pool.solvable_fields(id).unwrap();
        assert_eq!(pool.string(fields.name).unwrap(), name);
        assert_eq!(pool.string(fields.arch).unwrap(), arch);
        assert_eq!(pool.string(fields.evr).unwrap(), evr);
        assert_eq!(pool.solvable_repo(id).unwrap(), repo);
        assert!(
            !pool
                .dependencies(id, DependencyKind::Provides)
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            pool.package_checksum(id, PackageChecksumKind::PackageId)
                .unwrap(),
            Some(Checksum::Md5(_))
        ));
        if dist_type == DistType::Apk {
            assert_eq!(
                pool.package_source_name(id).unwrap().as_deref(),
                Some("busybox")
            );
            assert!(matches!(
                pool.package_checksum(id, PackageChecksumKind::HeaderId)
                    .unwrap(),
                Some(Checksum::Sha1(_))
            ));
        }
        assert_eq!(
            Path::new(&pool.package_location(id).unwrap().unwrap()).file_name(),
            path.file_name()
        );

        let bytes = pool.write_solv(repo).unwrap();
        let imported = pool.read_solv("cached packages", &bytes).unwrap();
        let restored = pool.repo_solvables(imported).unwrap();
        assert_eq!(restored.len(), 1);
        assert_eq!(pool.solvable_fields(restored[0]).unwrap(), fields);
        assert_eq!(
            pool.dependencies(restored[0], DependencyKind::Provides)
                .unwrap(),
            pool.dependencies(id, DependencyKind::Provides).unwrap()
        );
    }
}

#[test]
#[cfg_attr(miri, ignore)]
fn internalized_typed_metadata_survives_large_solv_roundtrip() {
    let mut pool = Pool::new(DistType::Rpm).unwrap();
    let repo = pool.add_repo("source").unwrap();
    let fields = SolvableFields {
        name: pool.intern_string("example").unwrap(),
        arch: pool.intern_string("x86_64").unwrap(),
        evr: pool.intern_string("2-1").unwrap(),
        vendor: Some(pool.intern_string("UBS").unwrap()),
    };
    let original = pool.add_solvable(repo, fields).unwrap();
    let dep = pool.parse_dep("example = 2-1").unwrap();
    pool.add_dependency(original, DependencyKind::Provides, dep)
        .unwrap();
    let data = pool.add_repodata(repo).unwrap();
    let settings = [
        (
            false,
            "ubs:large",
            MetadataValue::Str("metadata".repeat(2048)),
        ),
        (true, "ubs:max", MetadataValue::Num(u64::MAX)),
        (
            true,
            "ubs:vendor",
            MetadataValue::Id(fields.vendor.unwrap()),
        ),
        (
            true,
            "ubs:digest",
            MetadataValue::Checksum(Checksum::Sha256([0x42; 32])),
        ),
    ];
    let entry = |package, local| {
        if local {
            MetadataEntry::Package(package)
        } else {
            MetadataEntry::Repository
        }
    };
    for (local, key, value) in &settings {
        pool.set_metadata(
            data,
            entry(original, *local),
            MetadataKey::new(key).unwrap(),
            value,
        )
        .unwrap();
    }
    pool.internalize_repo(repo).unwrap();
    let bytes = pool.write_solv(repo).unwrap();
    assert!(bytes.len() > 8192, "cross the stdio buffer boundary");
    let loaded = pool.read_solv("roundtrip", &bytes).unwrap();
    let [restored] = pool.repo_solvables(loaded).unwrap().try_into().unwrap();
    assert_eq!(pool.solvable_fields(restored).unwrap(), fields);
    assert_eq!(
        pool.dependencies(restored, DependencyKind::Provides)
            .unwrap(),
        [dep]
    );
    for (local, key, value) in settings {
        assert_eq!(
            pool.metadata(
                loaded,
                entry(restored, local),
                MetadataKey::new(key).unwrap()
            )
            .unwrap(),
            Some(value)
        );
    }
}

#[test]
#[cfg_attr(miri, ignore)]
fn stale_and_foreign_handles_cannot_modify_a_live_repository() {
    let mut pool = Pool::new(DistType::Rpm).unwrap();
    let mut other = Pool::new(DistType::Rpm).unwrap();
    let repo = pool.add_repo("live").unwrap();
    let foreign = other.add_repo("foreign").unwrap();
    let dropped = pool.add_repodata(repo).unwrap();
    let kept = pool.add_repodata(repo).unwrap();
    pool.remove_repodata(dropped).unwrap();
    let key = MetadataKey::new("ubs:tag").unwrap();
    let one = MetadataValue::Num(1);
    assert!(matches!(
        pool.remove_repo(foreign),
        Err(SysError::InvalidId { .. })
    ));
    assert!(matches!(
        pool.set_metadata(dropped, MetadataEntry::Repository, key, &one),
        Err(SysError::InvalidId { .. })
    ));
    pool.set_metadata(kept, MetadataEntry::Repository, key, &one)
        .unwrap();
    pool.internalize_repodata(kept).unwrap();
    assert_eq!(
        pool.metadata(repo, MetadataEntry::Repository, key).unwrap(),
        Some(one)
    );
    pool.remove_repo(repo).unwrap();
    let reused = pool.add_repo("replacement").unwrap();
    assert!(matches!(
        pool.remove_repo(repo),
        Err(SysError::InvalidId { .. })
    ));
    assert_eq!(
        pool.metadata(reused, MetadataEntry::Repository, key)
            .unwrap(),
        None
    );
    let fields = SolvableFields {
        name: pool.intern_string("empty").unwrap(),
        arch: pool.intern_string("noarch").unwrap(),
        evr: pool.intern_string("1").unwrap(),
        vendor: None,
    };
    let pkg = pool.add_solvable(reused, fields).unwrap();
    assert_eq!(pool.package_location(pkg).unwrap(), None);
    assert_eq!(pool.package_source_name(pkg).unwrap(), None);
    assert_eq!(
        pool.package_checksum(pkg, PackageChecksumKind::PackageId)
            .unwrap(),
        None
    );
}
