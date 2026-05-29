mod app;
mod claude;
mod cli;
mod index;
mod model;
mod session;

use clap::Parser;

use crate::app::{print_error, run};
use crate::cli::Cli;

fn main() {
    let cli = Cli::parse();
    let json = cli.json;
    if let Err(error) = run(cli) {
        print_error(json, error);
        std::process::exit(1);
    }
}
