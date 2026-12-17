mod app;
mod claude;
mod cli;
mod index;
mod jsonl;
mod model;
mod session;

use clap::Parser;

use crate::app::{CliError, print_error, run};
use crate::cli::Cli;

fn main() {
    let cli = Cli::try_parse().unwrap_or_else(|error| {
        if error.use_stderr()
            && std::env::args_os()
                .skip(1)
                .take_while(|arg| arg != "--")
                .any(|arg| arg == "--json")
        {
            print_error(true, CliError::new("invalid_arguments", error.to_string()));
            std::process::exit(error.exit_code());
        }
        error.exit()
    });
    let json = cli.json;
    if let Err(error) = run(cli) {
        print_error(json, error);
        std::process::exit(1);
    }
}
