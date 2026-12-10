//! Database migration entry point (RFC-0001 §5; UBS-5).

#[derive(clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<()> {
    anyhow::bail!("ubs-admin migrate: not implemented yet")
}
