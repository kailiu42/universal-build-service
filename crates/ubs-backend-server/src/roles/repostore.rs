//! Binary repository storage entry point (RFC-0001 §6; UBS-10 and UBS-18).

#[derive(clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<()> {
    anyhow::bail!("ubs-backend repostore: not implemented yet")
}
