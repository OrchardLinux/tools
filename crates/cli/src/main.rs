//! orchard, the command line on its own (Orchard, the app, carries the same).
fn main() -> std::process::ExitCode {
    orchard_cli::main(std::env::args_os(), orchard_cli::Program::Cli)
}
