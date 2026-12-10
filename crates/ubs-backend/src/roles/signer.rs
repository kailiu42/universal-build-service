//! Signing service entry point (RFC-0001 §10; UBS-21).

#[derive(clap::Args)]
pub struct Args {}

pub async fn run(_args: Args) -> anyhow::Result<()> {
    anyhow::bail!("ubs-backend signer: not implemented yet")
}
