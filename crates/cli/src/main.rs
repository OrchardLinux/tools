//! orchard, the command line on its own (Orchard, the app, carries the same).
fn main() -> std::process::ExitCode {
    // A panic aborts (release builds): its message and stack into the log first.
    orchard_cache::panic_log::install();
    orchard_cli::main(std::env::args_os(), orchard_cli::Program::Cli)
}
