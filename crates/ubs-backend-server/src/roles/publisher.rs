//! Repository publication entry point (RFC-0001 §11; UBS-22).

#[derive(clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<()> {
    anyhow::bail!("ubs-backend publisher: not implemented yet")
}
