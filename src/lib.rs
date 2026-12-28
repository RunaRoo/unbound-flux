//! Unbound: Flux. The server binary (`main.rs`) and Magma's embedded
//! server (`embedded`) share this one crate.

#[cfg(all(feature = "cpplua", feature = "superfast-lua"))]
compile_error!("Cargo features 'cpplua' and 'superfast-lua' select incompatible mlua VM personalities; build superfast-lua with --no-default-features and explicitly enable the desired runtime features");

#[cfg(all(feature = "jvm-dist", feature = "terminal-ui"))]
compile_error!("Cargo features 'jvm-dist' and 'terminal-ui' are intentionally incompatible; the first JVM distribution is headless");

#[cfg(all(feature = "jvm-dist", not(feature = "rustlua")))]
compile_error!("Cargo feature 'jvm-dist' currently requires 'rustlua'");

#[cfg(all(feature = "jvm-dist", any(
    feature = "gui",
    feature = "cpplua",
    feature = "superfast-lua",
)))]
compile_error!("The first 'jvm-dist' personality is pure-Rust/headless/RustLua only; native bridges, GUI, cpplua, Luau/JIT, and Pluto are intentionally excluded");

#[cfg(feature = "llm-interface")]
pub(crate) mod llm_interface;
pub(crate) mod api;
pub mod client;

pub mod assets;
pub(crate) mod command;
pub(crate) mod combat;
pub(crate) mod config;
pub(crate) mod core;
pub mod diagnostics;
#[cfg(feature = "eula")]
pub(crate) mod eula;
pub(crate) mod entity;
pub(crate) mod filesystem;
pub mod game;
pub(crate) mod gameplay_lua;
#[cfg(feature = "jvm-dist")]
pub(crate) mod jvmcompat;
#[allow(dead_code)]
pub(crate) mod item;
pub(crate) mod scripting;
pub(crate) mod starbound_lua;
pub(crate) mod session;
#[cfg(feature = "spin-api")]
pub(crate) mod spin;
pub(crate) mod network;
pub(crate) mod rcon;
pub(crate) mod plugin;
pub(crate) mod runtime;
pub(crate) mod root;
#[cfg(feature = "terminal-ui")]
pub(crate) mod tui;
#[cfg(not(feature = "terminal-ui"))]
#[path = "tui_stub.rs"]
pub(crate) mod tui;
pub(crate) mod world;
pub(crate) mod worldgen;
pub(crate) mod universe;
pub mod version;

use anyhow::Result;
use clap::Parser;
use config::FluxConfig;
use std::time::Instant;

#[derive(Parser, Debug)]
#[command(name = "flux", version = version::VERSION, about = "Unbound: Flux Starbound server host")]
struct Cli {
    #[arg(long, default_value = "config/flux.toml")]
    config: std::path::PathBuf,

    /// Enable the interactive terminal dashboard. By default Flux uses a normal CLI log stream.
    #[arg(long)]
    tui: bool,

    /// Bootstrap or activate the optional OverhauledWorldGen module from worldgen_tuning/.
    #[arg(long)]
    worldoverhaul: bool,

    /// Test tool: run as a host program's core and carry TCP clients to it
    /// over the in-process bus.
    #[cfg(all(feature = "debug", not(feature = "jvm-dist")))]
    #[arg(long, hide = true)]
    bus_bridge: bool,
}

fn run() -> Result<()> {
    let boot_started = Instant::now();
    diagnostics::install_panic_hook();
    let cli = Cli::parse();
    #[cfg(feature = "jvm-dist")]
    if cli.tui {
        anyhow::bail!("--tui is unavailable in the experimental headless jvm-dist build");
    }
    #[cfg(feature = "eula")]
    if !eula::ensure_accepted()? {
        return Ok(());
    }
    #[cfg(all(feature = "debug", not(feature = "jvm-dist")))]
    if cli.bus_bridge {
        return client::bus_bridge::run(&cli.config);
    }
    let config = FluxConfig::load_or_create(&cli.config)?;
    filesystem::bootstrap(&cli.config, &config)?;
    let world_overhaul = if cli.worldoverhaul {
        #[cfg(feature = "overhauledworldgen")]
        {
            match universe::overhaul::prepare(&config)? {
                universe::overhaul::OverhaulStartup::Bootstrapped { root } => {
                    println!("OverhauledWorldGen tuning files created at {}", root.display());
                    println!("Edit {}/worlds/*.json, then run Flux again with --worldoverhaul.", root.display());
                    return Ok(());
                }
                universe::overhaul::OverhaulStartup::Active(runtime) => Some(runtime),
            }
        }
        #[cfg(not(feature = "overhauledworldgen"))]
        {
            anyhow::bail!(
                "--worldoverhaul requires a binary built with --features overhauledworldgen"
            );
        }
    } else {
        universe::guard_standard_startup(&config)?;
        None
    };
    let diagnostics = diagnostics::initialize(&config.logging, &config.crash, cli.tui)?;
    tracing::info!(
        phase = 0,
        version = version::VERSION,
        commit_date = version::DATE,
        source_fingerprint = version::SOURCE,
        gui_capable = cfg!(feature = "gui"),
        async_runtime = runtime_name(),
        tui = cli.tui,
        config = %cli.config.display(),
        "Starting Server Phase0: Booting up"
    );
    tracing::info!(
        phase = 0,
        elapsed_seconds = boot_started.elapsed().as_secs_f64(),
        "Boot up completed"
    );
    runtime::run(core::application::run(config, cli.tui, diagnostics.handle(), world_overhaul, None))
}

/// The `unbound-flux` command line: parse arguments, run until stopped.
pub fn cli_main() {
    if let Err(error) = run() {
        if let Some(missing) = error.downcast_ref::<world::w1::AssetsNotInstalled>() {
            eprintln!("{missing}");
            std::process::exit(1);
        }
        let code = diagnostics::fatal_error_code(&error);
        eprintln!("Flux failed [{code}]: {error:#}");
        if let Some(report) = diagnostics::report_fatal_error(&error) {
            eprintln!("Crash report: {}", report.display());
        }
        std::process::exit(1);
    }
}

fn runtime_name() -> &'static str {
    #[cfg(feature = "runtime-tokio")]
    { "tokio" }
    #[cfg(feature = "runtime-smol")]
    { "smol" }
    #[cfg(feature = "jvm-dist")]
    { "jvm" }
}

#[cfg(test)]
#[global_allocator]
static TEST_ALLOC: diagnostics::heap::CountingAlloc = diagnostics::heap::CountingAlloc;
