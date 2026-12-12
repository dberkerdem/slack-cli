use std::io::{self, IsTerminal};
use std::process::ExitCode;

use slack::cli::{LiveClientFactory, run_cli};

fn main() -> ExitCode {
    let mut stdout = io::stdout();
    let mut stderr = io::stderr();
    let code = run_cli(
        std::env::args_os().collect(),
        io::stdout().is_terminal(),
        &LiveClientFactory,
        &mut stdout,
        &mut stderr,
    );
    ExitCode::from(code)
}
