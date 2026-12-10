//! Worker gateway and job dispatch entry point (RFC-0001 §8; UBS-20).

#[derive(clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<()> {
    anyhow::bail!("ubs-backend dispatcher: not implemented yet")
}
