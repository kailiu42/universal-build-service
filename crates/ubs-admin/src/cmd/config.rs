//! Configuration maintenance entry point (RFC-0001 §16; UBS-4).

#[derive(clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<()> {
    anyhow::bail!("ubs-admin config: not implemented yet")
}
