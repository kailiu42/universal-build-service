//! Check the arch acceptance gate without a live cluster.

mod lifecycle;

#[test]
fn arch_rejects_insecure_bootstrap() -> anyhow::Result<()> {
    lifecycle::check_bootstrap("arch")
}

#[test]
fn arch_auth_failure_skips_the_package_lifecycle() -> anyhow::Result<()> {
    lifecycle::check_auth_failure("arch", "arch.withdraw")
}
