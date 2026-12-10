//! HTTP API process entry point (RFC-0001 §12; UBS-11).

#[derive(clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<()> {
    anyhow::bail!("ubs-api serve: not implemented yet")
}
