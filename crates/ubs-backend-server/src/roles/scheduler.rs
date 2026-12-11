//! Build scheduling entry point (RFC-0001 §7; UBS-19).

#[derive(clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<()> {
    anyhow::bail!("ubs-backend scheduler: not implemented yet")
}
