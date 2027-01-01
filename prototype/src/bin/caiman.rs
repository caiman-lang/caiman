//! Standalone `caiman` SDK CLI (`B-2531`).
//!
//! Subcommands: `build`, `run`, `sim`, `check`, `fmt`, `test`, `bench`, `doc`,
//! `audit`, `report`, `bind`, `proto`.

use std::process::ExitCode;

fn main() -> ExitCode {
    caiman_driver::run_sdk_cli(std::env::args().collect())
}
