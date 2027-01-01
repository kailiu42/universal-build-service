//! Check the Debian acceptance gate without a live cluster.

mod lifecycle;

#[test]
fn debian_rejects_insecure_bootstrap() -> anyhow::Result<()> {
    lifecycle::check_bootstrap("debian")
}

#[test]
fn debian_auth_failure_skips_the_package_lifecycle() -> anyhow::Result<()> {
    lifecycle::check_auth_failure("debian", "debian.restrict")
}
