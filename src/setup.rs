//! `bettrwrite setup` and `bettrwrite uninstall`.

use anyhow::{Result, bail};

#[derive(clap::Args)]
pub struct SetupArgs {}

#[derive(clap::Args)]
pub struct UninstallArgs {}

pub fn setup(_args: SetupArgs) -> Result<()> {
    bail!("not implemented")
}

pub fn uninstall(_args: UninstallArgs) -> Result<()> {
    bail!("not implemented")
}
