//! Binary entry point for Termwave.

#![forbid(unsafe_code)]

fn main() -> anyhow::Result<()> {
    termwave::cli::run()
}
