use super::*;
use crate::{DependencyKind, RepoId, SolvableFields};

#[test]
fn pool_is_send() {
    fn requires_send<T: Send>() {}
    requires_send::<Pool>();
}

#[test]
fn relation_tag_decodes_without_sign_extension() {
    assert_eq!(relation_index(42), None);
    assert_eq!(relation_index(i32::MIN), Some(0));
    assert_eq!(relation_index(i32::MIN | 42), Some(42));
    assert_eq!(relation_index(-1), Some(i32::MAX));
}

#[test]
fn only_live_slots_with_the_same_pool_and_generation_validate() {
    let mut handles = SolvableHandles::new();
    let id = handles.register(1, 2);
    assert_eq!(handles.checked(1, id).unwrap(), 2);
    assert!(handles.checked(2, id).is_err());
    assert!(handles.id(1, -1).is_err());
    assert!(handles.id(1, 3).is_err());
    handles.unregister(2);
    assert!(handles.checked(1, id).is_err());

    let replacement = handles.register(1, 2);
    assert!(handles.checked(1, id).is_err());
    assert_eq!(handles.checked(1, replacement).unwrap(), 2);
}

#[test]
#[cfg_attr(miri, ignore)]
fn evr_comparison_uses_each_distribution_and_full_release() {
    for (dist, lhs, rhs, expected) in [
        (DistType::Rpm, "1.0+foo", "1.0.foo", Ordering::Equal),
        (DistType::Deb, "1.0+foo", "1.0.foo", Ordering::Less),
        (DistType::Arch, "0:1.2-2", "1.2-1", Ordering::Greater),
        (DistType::Apk, "1.0_alpha1", "1.0", Ordering::Less),
        (DistType::Apk, "2.0-r11", "2.0-r2", Ordering::Greater),
    ] {
        let pool = Pool::new(dist).unwrap();
        assert_eq!(pool.evrcmp(lhs, rhs).unwrap(), expected, "{dist:?}");
        assert_eq!(
            pool.evrcmp(rhs, lhs).unwrap(),
            expected.reverse(),
            "{dist:?}",
        );
    }
}

#[test]
#[cfg_attr(miri, ignore)]
fn nul_is_rejected_before_native_calls() {
    let mut pool = Pool::new(DistType::Rpm).unwrap();
    assert!(matches!(
        pool.intern_string("name\0suffix"),
        Err(SysError::InteriorNul(_)),
    ));
    assert!(matches!(
        pool.lookup_string("name\0suffix"),
        Err(SysError::InteriorNul(_)),
    ));
    assert!(matches!(
        pool.parse_dep("name\0suffix"),
        Err(SysError::InteriorNul(_)),
    ));
    assert!(matches!(
        pool.evrcmp("1", "2\0suffix"),
        Err(SysError::InteriorNul(_)),
    ));
    assert_eq!(pool.lookup_string("name").unwrap(), None);
}

#[test]
#[cfg_attr(miri, ignore)]
fn dependency_traversal_and_testcase_round_trip() {
    let mut pool = Pool::new(DistType::Rpm).unwrap();
    let dep = pool.parse_dep("(compiler >= 2) | toolchain").unwrap();
    let Dep::Rel {
        op: RelOp::OR,
        lhs: Some(lhs),
        rhs: Some(rhs),
    } = pool.dependency(dep).unwrap()
    else {
        panic!("expected an OR relation")
    };

    let compiler = pool.intern_string("compiler").unwrap();
    let version = pool.intern_string("2").unwrap();
    assert_eq!(
        pool.dependency(lhs).unwrap(),
        Dep::Rel {
            op: RelOp::GE,
            lhs: Some(compiler.into()),
            rhs: Some(version.into()),
        },
    );
    assert_eq!(
        pool.dependency(rhs).unwrap(),
        Dep::Name(pool.lookup_string("toolchain").unwrap().unwrap()),
    );
    assert_eq!(pool.parse_dep("compiler >= 2").unwrap(), lhs);
    let text = pool.format_dep(dep).unwrap();
    assert_eq!(pool.parse_dep(&text).unwrap(), dep);
    assert!(matches!(
        pool.parse_dep("(compiler | toolchain"),
        Err(SysError::InvalidDependency(_)),
    ));
}

#[test]
#[cfg_attr(miri, ignore)]
fn ids_are_pool_local_even_when_native_ids_are_equal() {
    let mut one = Pool::new(DistType::Rpm).unwrap();
    let mut two = Pool::new(DistType::Rpm).unwrap();
    let first_name = one.intern_string("first").unwrap();
    let second_name = two.intern_string("second").unwrap();
    assert_eq!(first_name.raw, second_name.raw);
    assert!(two.string(first_name).is_err());
    assert!(two.dependency(first_name.into()).is_err());
    assert!(two.format_dep(first_name.into()).is_err());
}

#[test]
#[cfg_attr(miri, ignore)]
fn providers_remain_owned_when_lazy_relations_grow_native_storage() {
    let mut pool = Pool::new(DistType::Deb).unwrap();
    let repo = pool.add_repo("repo").unwrap();
    let v1 = add_package(&mut pool, repo, "compiler", "1");
    let v2 = add_package(&mut pool, repo, "compiler", "2");
    let name = pool.lookup_string("compiler").unwrap().unwrap();
    let name_copy = pool.string(name).unwrap();

    assert!(matches!(
        pool.providers(name.into()),
        Err(SysError::UnpreparedPool),
    ));
    pool.create_whatprovides();
    let full_list = pool.providers(name.into()).unwrap();
    // Grow both the 1024-slot native ID tables and the provider list storage.
    for version in 3..1100 {
        let higher = pool.parse_dep(&format!("compiler < {version}")).unwrap();
        assert_eq!(pool.providers(higher).unwrap(), [v1, v2]);
    }
    let missing = pool.intern_string("not-provided").unwrap();
    assert!(pool.providers(missing.into()).unwrap().is_empty());
    let newer = pool.parse_dep("compiler >= 2").unwrap();
    assert_eq!(pool.providers(newer).unwrap(), [v2]);
    assert_eq!(full_list, [v1, v2]);
    assert_eq!(pool.string(name).unwrap(), name_copy);
    assert_eq!(name_copy, "compiler");
}

#[test]
#[cfg_attr(miri, ignore)]
fn adding_a_provide_invalidates_an_existing_index() {
    let mut pool = Pool::new(DistType::Rpm).unwrap();
    let repo = pool.add_repo("repo").unwrap();
    let package = add_package(&mut pool, repo, "compiler", "2");
    let dep = pool.parse_dep("toolchain").unwrap();

    pool.create_whatprovides();
    assert!(pool.providers(dep).unwrap().is_empty());
    pool.add_dependency(package, DependencyKind::Provides, dep)
        .unwrap();
    assert!(matches!(pool.providers(dep), Err(SysError::UnpreparedPool)));
    pool.create_whatprovides();
    assert_eq!(pool.providers(dep).unwrap(), [package]);
}

#[test]
#[cfg_attr(miri, ignore)]
fn considered_filter_survives_growth_without_selecting_reused_slots() {
    let mut pool = Pool::new(DistType::Rpm).unwrap();
    let kept_repo = pool.add_repo("kept").unwrap();
    let removed_repo = pool.add_repo("removed").unwrap();
    let keep = add_package(&mut pool, kept_repo, "tool", "1");
    let removed = add_package(&mut pool, removed_repo, "tool", "2");
    let dep = pool.parse_dep("tool").unwrap();

    pool.set_considered(Some(&[keep, removed])).unwrap();
    pool.create_whatprovides();
    assert_eq!(pool.providers(dep).unwrap(), [keep, removed]);

    pool.remove_repo(removed_repo).unwrap();
    let new_repo = pool.add_repo("replacement").unwrap();
    let replacement = add_package(&mut pool, new_repo, "tool", "3");
    assert_eq!(replacement.raw, removed.raw);
    assert!(matches!(
        pool.set_considered(Some(&[removed])),
        Err(SysError::InvalidId { kind: "solvable" }),
    ));
    // Grow beyond one byte of the original bitmap.
    let mut all = vec![keep, replacement];
    for _ in 0..8 {
        all.push(add_package(&mut pool, new_repo, "tool", "3"));
    }
    assert!(matches!(pool.providers(dep), Err(SysError::UnpreparedPool)));
    pool.create_whatprovides();
    assert_eq!(pool.providers(dep).unwrap(), [keep]);

    pool.set_considered(Some(&[])).unwrap();
    pool.create_whatprovides();
    assert!(pool.providers(dep).unwrap().is_empty());

    pool.set_considered(None).unwrap();
    pool.create_whatprovides();
    assert_eq!(pool.providers(dep).unwrap(), all);
}

fn add_package(pool: &mut Pool, repo: RepoId, name: &str, version: &str) -> SolvableId {
    let provide = pool.parse_dep(&format!("{name} = {version}")).unwrap();
    let name = pool.intern_string(name).unwrap();
    let arch = pool.intern_string("x86_64").unwrap();
    let evr = pool.intern_string(version).unwrap();
    let id = pool
        .add_solvable(
            repo,
            SolvableFields {
                name,
                arch,
                evr,
                vendor: None,
            },
        )
        .unwrap();
    pool.add_dependency(id, DependencyKind::Provides, provide)
        .unwrap();
    id
}
