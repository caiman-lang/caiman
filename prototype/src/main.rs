//! `caiman-proto` binary entrypoint delegating to `caiman_driver`.

use std::process::ExitCode;

fn main() -> ExitCode {
    caiman_driver::run_proto_cli(std::env::args().collect())
}
