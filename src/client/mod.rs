//! Everything for the client: Flux as the core of another program (Magma runs it
//! for singleplayer). The packets themselves cross in `network::link`.
//!
//! The server is the one `unbound-flux.exe` runs. What differs:
//! - it starts once with the host and stays; the host's player joins and
//!   leaves through `connect` / `leave`, over the in-process bus
//!   (`network::link`), and no socket is opened unless the host asks for one
//!   (`set_listening`, Vanilla's "clientIPJoinable");
//! - assets come from the host's own list, so both sides read the same mods;
//! - every relative path in the config is resolved against the core's own
//!   folder (the working directory belongs to the host);
//! - the host stops it through `EmbeddedFlux::stop` instead of Ctrl-C.

#[cfg(all(feature = "debug", not(feature = "jvm-dist")))]
pub(crate) mod bus_bridge;

use crate::{
    api::metrics::MetricsApi, config::FluxConfig, network::NetworkServer,
    universe::settings::UniverseSettings, world::w2::W2Services,
};
pub use crate::network::link::LocalClient;
use anyhow::{bail, Context, Result};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::Instant,
};

static EMBEDDED: AtomicBool = AtomicBool::new(false);

/// True when Flux runs inside a host program.
pub(crate) fn is_embedded() -> bool {
    EMBEDDED.load(Ordering::Relaxed)
}

/// The running core, as the host's calls need it.
#[derive(Clone)]
pub(crate) struct Core {
    pub network: NetworkServer,
    pub worlds: W2Services,
}

struct Shared {
    state: EmbeddedState,
    metrics: Option<MetricsApi>,
    core: Option<Core>,
}

/// The application's side of the link to the host program.
#[derive(Clone)]
pub(crate) struct Host(Arc<(Mutex<Shared>, Condvar)>);

impl Host {
    fn new() -> Self {
        Self(Arc::new((Mutex::new(Shared { state: EmbeddedState::Starting, metrics: None, core: None }), Condvar::new())))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.0.0.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    fn update(&self, change: impl FnOnce(&mut Shared)) {
        change(&mut self.lock());
        self.0.1.notify_all();
    }

    pub(crate) fn publish_metrics(&self, metrics: &MetricsApi) {
        self.update(|shared| shared.metrics = Some(metrics.clone()));
    }

    /// Startup is complete: players may join.
    pub(crate) fn ready(&self, core: Core) {
        self.update(|shared| {
            shared.core = Some(core);
            shared.state = EmbeddedState::Running;
        });
    }

    fn ended(&self, state: EmbeddedState) {
        self.update(|shared| {
            shared.core = None;
            shared.state = state;
        });
    }

    /// The running core; waits while it is still starting.
    fn core(&self) -> Result<Core> {
        let mut shared = self.lock();
        while shared.state == EmbeddedState::Starting {
            shared = self.0.1.wait(shared).unwrap_or_else(|poison| poison.into_inner());
        }
        match (&shared.core, &shared.state) {
            (Some(core), _) => Ok(core.clone()),
            (None, EmbeddedState::Failed(error)) => bail!("the Flux core could not start: {error}"),
            (None, _) => bail!("the Flux core has stopped"),
        }
    }
}

/// What the host program decides for its core.
#[derive(Debug, Clone)]
pub struct CoreOptions {
    /// The core's own folder: config, universe, worlds, logs.
    pub directory: PathBuf,
    /// The host's `assetDirectories`, in its order.
    pub assets: Vec<PathBuf>,
    /// The host's `assetsSettings`; the core's own config where it has none.
    pub path_ignore: Option<Vec<String>>,
    pub digest_ignore: Option<Vec<String>>,
}

/// What the embedded server is doing.
#[derive(Debug, Clone, PartialEq)]
pub enum EmbeddedState {
    Starting,
    Running,
    Stopped,
    Failed(String),
}

/// One reading for an overlay. Tick figures are for the busiest world.
#[derive(Debug, Clone)]
pub struct EmbeddedStatus {
    pub state: EmbeddedState,
    pub version: &'static str,
    /// Where other players can join, while the host allows it.
    pub listening: Option<String>,
    pub uptime_secs: u64,
    pub players: u32,
    pub worlds: u32,
    pub entities: usize,
    pub busiest_world: String,
    pub target_tps: f64,
    pub tick_average_ms: f64,
    pub tick_p95_ms: f64,
    pub tick_max_ms: f64,
    /// Average tick time as a share of the tick budget (1.0 = the whole budget).
    pub tick_budget_used: f64,
    /// The phase that took longest in the busiest world's last tick.
    pub slowest_phase: Option<(String, f64)>,
    pub received_bytes_per_sec: u64,
    pub sent_bytes_per_sec: u64,
}

pub struct EmbeddedFlux {
    stop: async_channel::Sender<()>,
    thread: Mutex<Option<JoinHandle<()>>>,
    host: Host,
    bind: String,
    started: Instant,
}

/// Start the core in the background with `directory/config/flux.toml`
/// (created with defaults if missing). One per process.
pub fn start(options: CoreOptions) -> Result<EmbeddedFlux> {
    if EMBEDDED.swap(true, Ordering::SeqCst) {
        bail!("an embedded Flux core was already started in this process");
    }
    let root = std::path::absolute(&options.directory)
        .with_context(|| format!("resolve {}", options.directory.display()))?;
    let config_path = root.join("config").join("flux.toml");
    let mut config = rooted(FluxConfig::load_or_create(&config_path)?, &root)?;
    config.filesystem.asset_directories = options.assets.iter()
        .map(|path| std::path::absolute(path).map(|path| path.to_string_lossy().into_owned()))
        .collect::<std::io::Result<_>>().context("resolve the asset directories")?;
    if let Some(ignore) = options.path_ignore { config.assets.path_ignore = ignore; }
    if let Some(ignore) = options.digest_ignore { config.assets.digest_ignore = ignore; }
    // The storage self-check is a server-operator tool; it would run on
    // every start of the game.
    config.worlds.validate_on_start = false;
    crate::filesystem::bootstrap(&config_path, &config)?;
    crate::universe::guard_standard_startup(&config)?;
    let diagnostics = crate::diagnostics::initialize(&config.logging, &config.crash, false)?;

    let (stop, stop_receiver) = async_channel::bounded(1);
    crate::runtime::use_embedded_stop(stop_receiver);
    let host = Host::new();
    let bind = config.network.bind.clone();
    let thread_host = host.clone();
    let thread = std::thread::Builder::new()
        .name("flux-embedded".into())
        .spawn(move || {
            tracing::info!(version = crate::version::VERSION, "Starting the embedded Flux core");
            let application = std::panic::AssertUnwindSafe(|| crate::runtime::run(
                crate::core::application::run(config, false, diagnostics.handle(), None, Some(thread_host.clone())),
            ));
            // A host waiting in `core` must hear about a panic too.
            thread_host.ended(match std::panic::catch_unwind(application) {
                Ok(Ok(())) => EmbeddedState::Stopped,
                Ok(Err(error)) => {
                    tracing::error!(error = %format!("{error:#}"), "embedded Flux stopped with an error");
                    EmbeddedState::Failed(format!("{error:#}"))
                }
                Err(_) => EmbeddedState::Failed("internal error (see the crash report)".into()),
            });
        })
        .context("start the embedded Flux thread")?;
    Ok(EmbeddedFlux { stop, thread: Mutex::new(Some(thread)), host, bind, started: Instant::now() })
}

impl EmbeddedFlux {
    /// `UniverseServer::addLocalClient`: join as the host's own player.
    /// Waits while the core is still starting.
    pub fn connect(&self) -> Result<LocalClient> {
        let core = self.host.core()?;
        core.network.set_paused(false)?;
        core.network.connect_local()
    }

    /// The host's player is back at the title screen, where Vanilla stops
    /// its UniverseServer: everyone leaves, every World is stored and
    /// unloaded, and time stands still until the next `connect`.
    pub fn leave(&self) -> Result<()> {
        let core = self.host.core()?;
        crate::runtime::block_on(core.network.stop_listening());
        crate::runtime::block_on(core.network.disconnect_all("ServerShutdown"));
        core.worlds.unload_all()?;
        core.network.set_paused(true)?;
        if let Some(universe) = UniverseSettings::global() { universe.save()?; }
        Ok(())
    }

    /// `UniverseServer::setPause`; ignored while other players are here.
    pub fn set_paused(&self, paused: bool) -> Result<()> {
        self.host.core()?.network.set_paused(paused)
    }

    /// `UniverseServer::setListeningTcp`: let others join over the network,
    /// at `network.bind` of the core's config.
    pub fn set_listening(&self, listening: bool) -> Result<()> {
        let network = self.host.core()?.network;
        if listening == network.is_listening() { return Ok(()); }
        if listening {
            crate::runtime::block_on(async move { network.listen(&self.bind).await })
        } else {
            crate::runtime::block_on(network.stop_listening());
            Ok(())
        }
    }

    /// `UniverseServer::maxClients`.
    pub fn max_clients(&self) -> u32 {
        self.host.core().map_or(0, |core| u32::try_from(core.network.max_connections()).unwrap_or(u32::MAX))
    }

    pub fn status(&self) -> EmbeddedStatus {
        let (state, metrics, core) = {
            let shared = self.host.lock();
            (shared.state.clone(), shared.metrics.clone(), shared.core.clone())
        };
        let mut status = EmbeddedStatus {
            state,
            version: crate::version::VERSION,
            listening: core.and_then(|core| core.network.listening_addresses().first().map(ToString::to_string)),
            uptime_secs: self.started.elapsed().as_secs(),
            players: 0,
            worlds: 0,
            entities: 0,
            busiest_world: String::new(),
            target_tps: 0.0,
            tick_average_ms: 0.0,
            tick_p95_ms: 0.0,
            tick_max_ms: 0.0,
            tick_budget_used: 0.0,
            slowest_phase: None,
            received_bytes_per_sec: 0,
            sent_bytes_per_sec: 0,
        };
        let Some(metrics) = metrics else { return status };
        let process = metrics.snapshot();
        status.players = process.players;
        status.received_bytes_per_sec = process.received_bytes_per_sec;
        status.sent_bytes_per_sec = process.sent_bytes_per_sec;
        let worlds = metrics.world_snapshots();
        status.worlds = worlds.len() as u32;
        status.entities = worlds.values().map(|world| world.entities).sum();
        if let Some(busiest) = worlds.values().max_by(|a, b| a.average_tick_utilisation.total_cmp(&b.average_tick_utilisation)) {
            status.busiest_world = busiest.world.clone();
            status.target_tps = busiest.target_tps;
            status.tick_average_ms = busiest.average_tick_milliseconds;
            status.tick_p95_ms = busiest.p95_tick_milliseconds;
            status.tick_max_ms = busiest.maximum_tick_milliseconds;
            status.tick_budget_used = busiest.average_tick_utilisation;
            status.slowest_phase = busiest
                .phases
                .iter()
                .max_by(|a, b| a.last_milliseconds.total_cmp(&b.last_milliseconds))
                .map(|phase| (phase.phase.clone(), phase.last_milliseconds));
        }
        status
    }

    /// Save the worlds and stop. Blocks until the server has finished.
    pub fn stop(&self) {
        let _ = self.stop.try_send(());
        let thread = self.thread.lock().unwrap_or_else(|poison| poison.into_inner()).take();
        if let Some(thread) = thread {
            let _ = thread.join();
        }
    }
}

impl Drop for EmbeddedFlux {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Every relative path in the config, resolved against `root`. Paths are the
/// config's string values whose key ends in `directory`, `_file` or `path`.
fn rooted(config: FluxConfig, root: &Path) -> Result<FluxConfig> {
    fn walk(value: &mut toml::Value, key: &str, root: &Path) {
        match value {
            toml::Value::Table(table) => {
                for (key, value) in table.iter_mut() {
                    walk(value, key, root);
                }
            }
            toml::Value::String(text) if is_path_key(key) && !text.is_empty() && Path::new(text.as_str()).is_relative() => {
                *text = root.join(text.as_str()).to_string_lossy().into_owned();
            }
            _ => {}
        }
    }
    let mut value = toml::Value::try_from(&config).context("serialize the Flux config")?;
    walk(&mut value, "", root);
    value.try_into().context("reload the Flux config")
}

fn is_path_key(key: &str) -> bool {
    key.ends_with("directory") || key.ends_with("_file") || key == "path" || key.ends_with("_path")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn config_paths_are_rooted() {
        let root = PathBuf::from(if cfg!(windows) { "C:\\flux-root" } else { "/flux-root" });
        let config = rooted(FluxConfig::default(), &root).unwrap();
        for path in [&config.filesystem.storage_directory, &config.filesystem.assets_directory, &config.worlds.directory] {
            assert!(path.is_empty() || Path::new(path).starts_with(&root), "{path}");
        }
    }
}
