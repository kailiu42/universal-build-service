//! Storage consistency check entry point (RFC-0001 §§4–5; UBS-2).

#[derive(clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<()> {
    anyhow::bail!("ubs-admin fsck: not implemented yet")
}
