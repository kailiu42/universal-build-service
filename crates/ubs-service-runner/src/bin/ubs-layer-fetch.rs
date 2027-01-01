//! Fetches one bounded Git tree in the layer synchronization sandbox.

mod layer_fetch;
#[path = "../layer_sync/wire.rs"]
pub(crate) mod layer_sync_wire;

use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    match layer_fetch::run(
        Path::new("/input"),
        Path::new("/output"),
        Path::new("/work"),
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

#[cfg(test)]
#[path = "layer_fetch/tests.rs"]
mod tests;
