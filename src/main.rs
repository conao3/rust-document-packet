mod cli;
mod error;
mod manifest;
mod packet;
mod pdf;
mod render;

fn main() {
    std::process::exit(cli::main());
}
