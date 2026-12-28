use anyhow::{Context, Result};
use unbound_flux::assets::{pack_directory, AssetPackerConfig};
use clap::Parser;
use std::{path::PathBuf, time::Instant};

#[derive(Debug, Parser)]
#[command(name = "asset_packer", version, about = "Pack a Starbound asset directory into an SBAsset6 .pak file")]
struct Cli {
    /// JSON configuration containing globalIgnore, serverIgnore and extensionOrdering.
    #[arg(short = 'c', long = "configFile", alias = "config")]
    config: Option<PathBuf>,

    /// Apply serverIgnore entries from the packer configuration.
    #[arg(short = 's', long = "server")]
    server: bool,

    /// Print every asset as it is packed.
    #[arg(short = 'v', long = "verbose")]
    verbose: bool,

    /// Asset directory to pack.
    assets: PathBuf,

    /// Output .pak filename.
    output: PathBuf,
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    let started = Instant::now();
    let config = cli
        .config
        .as_deref()
        .map(AssetPackerConfig::from_file)
        .transpose()?
        .unwrap_or_default();
    let summary = pack_directory(&cli.assets, &cli.output, &config, cli.server, cli.verbose)
        .with_context(|| format!("pack {} into {}", cli.assets.display(), cli.output.display()))?;
    println!(
        "Packed {} assets ({} payload bytes, {} output bytes) to {} in {:.3}s",
        summary.files,
        summary.payload_bytes,
        summary.output_bytes,
        cli.output.display(),
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("asset_packer failed: {error:#}");
        std::process::exit(1);
    }
}
