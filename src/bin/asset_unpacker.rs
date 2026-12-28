use anyhow::{Context, Result};
use unbound_flux::assets::unpack_file;
use clap::Parser;
use std::{path::PathBuf, time::Instant};

#[derive(Debug, Parser)]
#[command(name = "asset_unpacker", version, about = "Unpack a Starbound SBAsset6 .pak file")]
struct Cli {
    /// Input .pak filename.
    input: PathBuf,

    /// Output directory.
    output: PathBuf,
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    let started = Instant::now();
    let summary = unpack_file(&cli.input, &cli.output, false)
        .with_context(|| format!("unpack {} into {}", cli.input.display(), cli.output.display()))?;
    println!(
        "Unpacked {} assets ({} payload bytes) from {} to {} in {:.3}s",
        summary.files,
        summary.payload_bytes,
        cli.input.display(),
        cli.output.display(),
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("asset_unpacker failed: {error:#}");
        std::process::exit(1);
    }
}
