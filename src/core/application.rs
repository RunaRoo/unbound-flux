use crate::{
    api::FluxApi,
    command::CommandConsole,
    config::FluxConfig,
    core::metrics::MetricsRegistry,
    diagnostics::DiagnosticsHandle,
    network::NetworkServer,
    gameplay_lua::WorldGameplayLuaFactory,
    starbound_lua::gameplay::runtime::StarboundLuaRuntimeFactory,
    plugin::{host::{PluginHostHandle, PureRustPluginHost}, PluginRegistry},
    runtime,
    session::{load_or_create_server_uuid, SessionHub},
    tui::TuiHandle,
    universe::{OverhaulRuntime, UniverseServices},
    world::{w1::W1Services, w2::W2Services},
};
use anyhow::{bail, Context, Result};
use futures_lite::future;
use serde_json::json;
use std::{path::{Path, PathBuf}, sync::Arc, time::{Duration, Instant}};
#[cfg(not(feature = "jvm-dist"))]
use std::process::Command;

pub async fn run(
    config: FluxConfig,
    tui_enabled: bool,
    diagnostics: DiagnosticsHandle,
    world_overhaul: Option<OverhaulRuntime>,
    host: Option<crate::client::Host>,
) -> Result<()> {
    let startup_started = Instant::now();
    #[cfg(feature = "spin-api")]
    let _spin_registry = {
        tracing::info!(
            api_version = crate::spin::SPIN_API_VERSION,
            runtime = "pure_rust",
            "experimental SpinAPI registry enabled"
        );
        crate::spin::SpinRegistry::new()
    };

    tracing::info!(
        world_authority = "rust",
        session_authority = "rust",
        "Starting Rust-authoritative Flux runtime"
    );

    let api = FluxApi::new(&config.filesystem.reports_directory);
    let metrics = api.metrics().clone();
    if let Some(host) = &host { host.publish_metrics(&metrics); }

    let phase1 = Instant::now();
    tracing::info!(phase = 1, "Starting Server Phase1: Loading universe configuration");
    let universe = UniverseServices::initialize(world_overhaul);
    let universe_summary = universe.summary();
    tracing::info!(
        phase = 1,
        elapsed_seconds = phase1.elapsed().as_secs_f64(),
        overhauled = universe_summary.overhauled,
        profiles = universe_summary.profiles,
        "Universe configuration loaded"
    );

    let phase2 = Instant::now();
    tracing::info!(phase = 2, "Starting Server Phase2: Loading Assets");
    crate::starbound_lua::gameplay::report::initialize(
        &config.filesystem.logs_directory,
        &config.filesystem.reports_directory,
        &config.lua.error_policy,
    );
    let world_w1 = W1Services::initialize(&config)?;
    let starbound_lua_runtime = StarboundLuaRuntimeFactory::initialize(&config.lua, world_w1.root.clone())?;
    crate::starbound_lua::gameplay::report::record_runtime(
        &config.lua,
        starbound_lua_runtime.backend(),
        starbound_lua_runtime.descriptor(),
        starbound_lua_runtime.api_contract(),
        &world_w1.root.asset_digest_hex(),
    );
    let gameplay_lua = Arc::new(WorldGameplayLuaFactory::new(
        world_w1.root.clone(),
        starbound_lua_runtime.api_contract(),
        starbound_lua_runtime.backend(),
    ));
    tracing::info!(
        phase = 2,
        elapsed_seconds = phase2.elapsed().as_secs_f64(),
        assets = world_w1.root.asset_count(),
        materials = world_w1.root.material_count(),
        biomes = world_w1.root.biome_count(),
        species = world_w1.root.species_count(),
        asset_digest = %world_w1.root.asset_digest_hex(),
        "Asset loading completed"
    );

    let phase3 = Instant::now();
    tracing::info!(phase = 3, "Starting Server Phase3: Opening world storage and actors");
    let world_w2 = W2Services::initialize(
        &config,
        world_w1.root.clone(),
        world_w1.inventories.clone(),
        world_w1.crafting.clone(),
        metrics.clone(),
        Some(gameplay_lua.clone()),
    )?;
    world_w2.spawn_instance_housekeeping();
    tracing::info!(
        phase = 3,
        elapsed_seconds = phase3.elapsed().as_secs_f64(),
        stored_worlds = world_w2.stored_world_keys().map(|worlds| worlds.len()).unwrap_or(0),
        "World storage and actors ready"
    );

    if cfg!(feature = "debug") && config.worlds.validate_on_start {
        // One folder per process: two servers started together from the same
        // folder used to overwrite each other's files and fail to start.
        let temporary = std::env::temp_dir().join(format!("flux-w2-pure-startup-validation-{}", crate::runtime::process_id()));
        if temporary.exists() { let _ = std::fs::remove_dir_all(&temporary); }
        let report = crate::world::w2::validate(&temporary);
        let _ = std::fs::remove_dir_all(&temporary);
        let report = report?;
        let report_path = Path::new(&config.filesystem.reports_directory).join("world-w2.json");
        report.write_json(&report_path)?;
        tracing::info!(
            passed = report.passed,
            checks = report.checks.len(),
            failed = report.failed_count(),
            report = %report_path.display(),
            "pure-Rust World storage/runtime validation completed"
        );
    }

    let starbound_lua_descriptor = starbound_lua_runtime.descriptor();
    tracing::info!(
        configured_backend = %config.lua.backend,
        selected_backend = starbound_lua_runtime.backend().name(),
        lua_engine = starbound_lua_descriptor.implementation,
        lua_language = starbound_lua_descriptor.language,
        lua_jit = starbound_lua_descriptor.jit,
        lua_api_dialect = starbound_lua_runtime.api_contract().dialect_name(),
        active_item_lifecycle = crate::item::active_item_backend_supported(starbound_lua_runtime.backend()),
        active_item_world_api = false,
        starbound_lua_api_live = "base-live/context-gated",
        "LunaticEngine gameplay Lua base environment qualified; World/status/movement/combat namespaces remain gated behind authoritative services"
    );

    let phase4 = Instant::now();
    tracing::info!(phase = 4, "Starting Server Phase4: Loading sessions, permissions, and plugins");
    let server_uuid = load_or_create_server_uuid(
        Path::new(&config.filesystem.universe_directory),
        &world_w1.root.asset_digest_hex(),
    )?;
    let sessions = SessionHub::new(server_uuid, config.network.max_connections);
    sessions.set_inventory_service(world_w1.inventories.clone())?;
    sessions.set_active_item_registry(Arc::new(crate::item::ActiveItemRegistry::new(
        world_w1.assets.clone(),
        world_w1.root.items().clone(),
    )))?;
    sessions.load_permission_store(
        Path::new(&config.filesystem.universe_directory).join("command-permissions.json")
    )?;
    sessions.load_revive_store(
        Path::new(&config.filesystem.universe_directory).join("player-revive-warps.json")
    )?;
    sessions.load_admin_store(
        Path::new(&config.filesystem.universe_directory).join("player-admin-states.json")
    )?;
    crate::worldgen::celestial_master::set_storage_directory(Path::new(&config.filesystem.universe_directory));
    sessions.load_ship_location_store(
        Path::new(&config.filesystem.universe_directory).join("player-ship-locations.json")
    )?;
    sessions.set_admin_command_policy(config.network.allow_admin_commands, config.network.allow_admin_commands_from_anyone);
    crate::universe::settings::UniverseSettings::install(crate::universe::settings::UniverseSettings::load(
        Some(Path::new(&config.filesystem.universe_directory).join("universe-flags.json")),
        Some(world_w1.assets.as_ref()),
    )?).save_with(world_w2.writeback().clone());
    let plugins = PluginRegistry::discover(
        &config.plugins,
        starbound_lua_runtime.backend(),
        PluginHostHandle::new(PureRustPluginHost::new(sessions.clone(), world_w2.clone())),
        world_w2.clone(),
    )?;
    plugins.notify_json_hook("server.starting", &json!({
        "version": crate::version::VERSION,
        "runtime": runtime::runtime_name(),
        "engine": "pureRust",
        "nativeHandlers": false,
    })).await;
    tracing::info!(
        phase = 4,
        elapsed_seconds = phase4.elapsed().as_secs_f64(),
        plugins = plugins.len(),
        max_connections = config.network.max_connections,
        "Sessions, permissions, and plugins ready"
    );

    if !config.network.enabled && host.is_none() {
        bail!("network.enabled=false is invalid for the pure-Rust runtime because no native TCP fallback exists");
    }
    let phase5 = Instant::now();
    tracing::info!(phase = 5, embedded = host.is_some(), "Starting Server Phase5: Opening the session front door");
    let network = NetworkServer::new(
        config.network.clone(), sessions.clone(), plugins.clone(), world_w2.clone(),
        PathBuf::from(&config.filesystem.reports_directory),
    )?;
    // Inside a host program the front door is the in-process bus; the host
    // decides when others may join over the network.
    if host.is_none() { network.listen(&config.network.bind).await?; }
    tracing::info!(
        phase = 5,
        elapsed_seconds = phase5.elapsed().as_secs_f64(),
        "Session front door ready; server startup completed"
    );
    let listening_addresses = network
        .listening_addresses()
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    plugins.notify_json_hook("server.ready", &json!({
        "bind": config.network.bind,
        "listeningAddresses": listening_addresses.clone(),
        // No default World (Vanilla creates every World on demand).
        "storedWorlds": world_w2.stored_world_keys().unwrap_or_default(),
        "nativeHandlers": false,
    })).await;
    let startup_seconds = startup_started.elapsed().as_secs_f64();
    tracing::info!(
        startup_seconds,
        listening_addresses = ?listening_addresses,
        "Server up and running, took {:.3} seconds, listening addresses: {}",
        startup_seconds,
        listening_addresses.join(", ")
    );

    metrics.update(|snapshot| {
        snapshot.plugins = plugins.len();
        snapshot.native_running = false;
        snapshot.bridge_connections = 0;
    });

    if let Some(host) = &host {
        // Time stands still until the host's player joins.
        network.set_paused(true)?;
        host.ready(crate::client::Core { network: network.clone(), worlds: world_w2.clone() });
    }

    let (ui_shutdown_sender, ui_shutdown_receiver) = async_channel::bounded::<()>(1);
    let tui = if tui_enabled {
        Some(TuiHandle::start(metrics.clone(), diagnostics.logs(), ui_shutdown_sender.clone())?)
    } else { None };
    // Embedded in Magma the host owns stdin (there may be none: end of input
    // would read as `stop`); admin commands then come from chat or RCON.
    let console = (!tui_enabled && !host.is_some()).then(CommandConsole::start);

    let rcon=if config.rcon.enabled {
        let network=network.clone();let sessions=sessions.clone();let w1=world_w1.clone();let w2=world_w2.clone();let metrics=metrics.clone();let stop=ui_shutdown_sender.clone();
        Some(crate::rcon::PureRcon::start(config.rcon.clone(),Arc::new(move |line| {
            if let Some(response)=network.control(line,"rcon-root")? {return Ok(response);}
            match execute_console(line,&sessions,&network,&w1,&w2,&metrics)? {
                ConsoleAction::Continue=>Ok("Command completed".into()),
                ConsoleAction::Stop=>{let _=stop.try_send(());Ok("Server stopping".into())},
                ConsoleAction::Reboot=>bail!("RCON reboot is unavailable; use stop and the service supervisor"),
            }
        })).await?)
    } else {None};

    enum StopReason { Signal(Result<()>), Tui, Command { reboot: bool } }
    let command_loop = async {
        let Some(console) = console else {
            future::pending::<()>().await;
            unreachable!();
        };
        while let Some(line) = console.next().await {
            match execute_console(&line, &sessions, &network, &world_w1, &world_w2, &metrics) {
                Ok(ConsoleAction::Continue) => {}
                Ok(ConsoleAction::Stop) => return StopReason::Command { reboot: false },
                Ok(ConsoleAction::Reboot) => return StopReason::Command { reboot: true },
                Err(error) => tracing::error!(command = %line, error = %format!("{error:#}"), "pure-Rust console command failed"),
            }
        }
        StopReason::Command { reboot: false }
    };

    let started = Instant::now();
    let metrics_loop = async {
        let mut previous_rx = 0u64;
        let mut previous_tx = 0u64;
        let mut previous_sample = Instant::now();
        let mut next_report = Instant::now();
        loop {
            let network_snapshot = network.snapshot();
            let now = Instant::now();
            let elapsed = now.duration_since(previous_sample).as_secs_f64().max(0.001);
            let rx_rate = ((network_snapshot.received_bytes.saturating_sub(previous_rx)) as f64 / elapsed) as u64;
            let tx_rate = ((network_snapshot.sent_bytes.saturating_sub(previous_tx)) as f64 / elapsed) as u64;
            previous_rx = network_snapshot.received_bytes;
            previous_tx = network_snapshot.sent_bytes;
            previous_sample = now;

            let world_aggregate = metrics.aggregate_worlds();
            metrics.update(|snapshot| {
                snapshot.players = u32::try_from(sessions.active_count()).unwrap_or(u32::MAX);
                snapshot.active_worlds = u32::try_from(world_w2.loaded_rust_world_count().unwrap_or(0)).unwrap_or(u32::MAX);
                snapshot.active_system_worlds = 0;
                snapshot.average_world_tps = world_aggregate.average_target_tps;
                snapshot.minimum_world_tps = world_aggregate.minimum_target_tps;
                snapshot.average_ping_millis = 0;
                snapshot.max_ping_millis = 0;
                snapshot.native_running = false;
                snapshot.bridge_connections = 0;
                snapshot.active_tcp_connections = network_snapshot.active_connections;
                snapshot.accepted_connections = network_snapshot.accepted_connections;
                snapshot.rejected_connections = network_snapshot.rejected_connections;
                snapshot.received_bytes = network_snapshot.received_bytes;
                snapshot.sent_bytes = network_snapshot.sent_bytes;
                snapshot.received_bytes_per_sec = rx_rate;
                snapshot.sent_bytes_per_sec = tx_rate;
                snapshot.tracked_async_tasks = runtime::active_task_count();
                snapshot.plugins = plugins.len();
                snapshot.uptime_secs = started.elapsed().as_secs();
            });
            diagnostics.update_metrics(metrics.snapshot());
            #[cfg(feature = "debug")]
            if now >= next_report {
                crate::starbound_lua::gameplay::report::flush_pending();
                if let Err(error) = metrics.write_report() {
                    tracing::warn!(%error, "failed to write unified PerformanceReport");
                }
                next_report = now + Duration::from_secs(5);
            }
            #[cfg(not(feature = "debug"))]
            let _ = (now, &mut next_report);
            runtime::sleep(Duration::from_millis(500)).await;
        }
    };

    let reason = future::race(
        future::race(
            async { StopReason::Signal(runtime::shutdown_signal().await) },
            async { let _ = ui_shutdown_receiver.recv().await; StopReason::Tui },
        ),
        future::race(command_loop, async { metrics_loop.await; StopReason::Command { reboot: false } }),
    ).await;

    match &reason {
        StopReason::Signal(Ok(())) => tracing::info!("shutdown signal received"),
        StopReason::Signal(Err(error)) => tracing::error!(error = %format!("{error:#}"), "shutdown signal handler failed"),
        StopReason::Tui => tracing::info!("shutdown requested from TUI"),
        StopReason::Command { reboot } => tracing::info!(reboot = *reboot, "shutdown requested from pure-Rust console"),
    }
    let reboot_requested = matches!(reason, StopReason::Command { reboot: true });
    plugins.notify_json_hook("server.stopping", &json!({ "runtime": "pureRust" })).await;
    if let Some(tui) = tui { tui.stop(); }
    if let Some(rcon)=rcon {rcon.shutdown().await;}
    network.shutdown().await;
    let stopped = world_w2.shutdown_all()?;
    tracing::info!(stopped_world_actors = stopped, "Rust World actors flushed and stopped");
    diagnostics.update_metrics(metrics.snapshot());
    #[cfg(feature = "debug")]
    {
        if let Err(error) = metrics.write_report() {
            tracing::warn!(%error, "failed to write final unified PerformanceReport");
        }
        crate::starbound_lua::gameplay::report::flush_pending();
    }
    tracing::info!(reboot_requested, "Flux Rust-authoritative shutdown complete");
    if reboot_requested {
        #[cfg(not(feature = "jvm-dist"))]
        {
            let executable = std::env::current_exe().context("resolve current Flux executable for reboot")?;
            let arguments = std::env::args_os().skip(1).collect::<Vec<_>>();
            Command::new(&executable)
                .args(arguments)
                .spawn()
                .with_context(|| format!("restart {}", executable.display()))?;
            tracing::info!(executable = %executable.display(), "replacement Flux process started");
        }
        #[cfg(feature = "jvm-dist")]
        tracing::warn!("reboot is not available in the experimental Java build");
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConsoleAction { Continue, Stop, Reboot }

fn execute_console(
    line: &str,
    sessions: &SessionHub,
    network: &NetworkServer,
    world_w1: &W1Services,
    world_w2: &W2Services,
    metrics: &MetricsRegistry,
) -> Result<ConsoleAction> {
    let line = line.trim().trim_start_matches('/');
    if line.is_empty() { return Ok(ConsoleAction::Continue); }
    let (command, arguments) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let command = command.to_ascii_lowercase();
    let command = crate::command::registry::canonical_name(&command)
        .unwrap_or(command.as_str())
        .to_owned();
    if let Some(response)=network.control(line,"console-root")? {
        tracing::info!("{response}");return Ok(ConsoleAction::Continue);
    }
    if crate::command::world::execute_console(&command, arguments, world_w2)? {
        return Ok(ConsoleAction::Continue);
    }
    match command.as_str() {
        "save"=>{let count=world_w2.flush_all()?;tracing::info!(records=count,"Explicit storage checkpoint completed");},
        "stop" | "quit" | "exit" => return Ok(ConsoleAction::Stop),
        "reboot" | "restart" => return Ok(ConsoleAction::Reboot),
        "version" => tracing::info!("{}", crate::version::describe()),
        "help" => {
            let help = crate::command::registry::help(arguments, false)
                .unwrap_or_else(|| format!("Unknown command '{}'. Use help.", arguments.trim()));
            tracing::info!("{help}");
        },
        #[cfg(feature = "gui")]
        "__gui_status" => {
            let network_snapshot = network.snapshot();
            let stats = world_w2.loaded_world_stats()?;
            let performances: Vec<_> = stats.iter().filter_map(|value| value.performance.as_ref()).collect();
            let worst = |pick: fn(&crate::world::w2::WorldPerformanceStats) -> f64| performances.iter().map(|value| pick(value)).fold(0.0, f64::max);
            let snapshot = metrics.snapshot();
            tracing::info!(
                target: "flux_gui_metrics",
                players = sessions.active_count(),
                active_worlds = world_w2.loaded_rust_world_count()?,
                entities = performances.iter().map(|value| value.entities).sum::<usize>(),
                tick_ms = worst(|value| value.average_tick_milliseconds as f64),
                p95_tick_ms = worst(|value| value.p95_tick_milliseconds as f64),
                tick_utilisation_percent = worst(|value| value.average_tick_utilisation as f64) * 100.0,
                p95_tick_utilisation_percent = worst(|value| value.p95_tick_utilisation as f64) * 100.0,
                rx_bytes = network_snapshot.received_bytes,
                tx_bytes = network_snapshot.sent_bytes,
                rx_per_sec = snapshot.received_bytes_per_sec,
                tx_per_sec = snapshot.sent_bytes_per_sec,
                async_tasks = runtime::active_task_count(),
                uptime_secs = snapshot.uptime_secs,
                "FLUX_GUI_METRICS"
            );
        }
        "status" => {
            let network = network.snapshot();
            let stats = world_w2.loaded_world_stats()?;
            tracing::info!(
                sessions = sessions.active_count(),
                loaded_worlds = stats.len(),
                stored_worlds = world_w2.stored_world_keys()?.len(),
                entities = stats.iter().filter_map(|value| value.performance.as_ref()).map(|value| value.entities).sum::<usize>(),
                rx_bytes = network.received_bytes,
                tx_bytes = network.sent_bytes,
                native_running = false,
                "pure-Rust Flux status"
            );
            for value in &stats {
                tracing::info!(
                    world = %value.info.world,
                    entities = value.performance.as_ref().map_or(0, |value| value.entities),
                    tick_utilisation = value.performance.as_ref().map_or(0.0, |value| value.average_tick_utilisation),
                    "running World"
                );
            }
        }
        "sessions" | "connections" => {
            let values = network.sessions();
            if values.is_empty() { tracing::info!("No active sessions"); }
            for value in values {
                tracing::info!(
                    connection_id = value.connection_id,
                    remote = %value.remote,
                    player = value.player_name.as_deref().unwrap_or("<handshake>"),
                    uuid = value.player_uuid.as_deref().unwrap_or("<unknown>"),
                    state = ?value.handshake_state,
                    world = value.world.as_deref().unwrap_or("<none>"),
                    ghost = value.ghost,
                    spectator = value.spectator.enabled,
                    "pure-Rust session"
                );
            }
        }
        "storage" => {
            if arguments.trim() != "compact" { bail!("usage: storage compact"); }
            let worlds = world_w2.clone();
            tracing::info!("compressing the stored Worlds; the server keeps running");
            std::thread::Builder::new().name("flux-compact".into()).spawn(move || match worlds.compact_storage() {
                Ok(done) => tracing::info!(files = done.files, converted = done.converted, failed = done.failed,
                    megabytes_before = done.bytes_before >> 20, megabytes_after = done.bytes_after >> 20, "stored Worlds compressed"),
                Err(error) => tracing::error!(error = %format!("{error:#}"), "stored Worlds could not be compressed"),
            })?;
        }
        "say" => {
            if arguments.trim().is_empty() { bail!("usage: say <message>"); }
            sessions.broadcast("Server", arguments.trim())?;
        }
        "admin" | "deadmin" => {
            let player = arguments.trim();
            if player.is_empty() { bail!("usage: {command} <player-name>"); }
            let session = sessions.find_player(player).with_context(|| format!("connected player '{player}' not found"))?;
            let enabled = command == "admin";
            sessions.set_admin(session.connection_id, enabled)?;
            sessions.send_client_context(session.connection_id, Some(enabled), None)?;
            tracing::info!(player, connection_id = session.connection_id, administrator = enabled, "Rust administrator policy changed");
        }
        "disconnect" => {
            let id = arguments.trim().parse::<u64>().context("usage: disconnect <connection-id>")?;
            network.disconnect_connection(id)?;
        }
        "banconn" => {
            let id = arguments.trim().parse::<u64>().context("usage: banconn <connection-id>")?;
            let ip = network.ban_connection(id)?;
            tracing::info!(%ip, connection_id = id, "runtime IP banned");
        }
        "unbanconn" => {
            let ip = arguments.trim().parse::<std::net::IpAddr>().context("usage: unbanconn <ip>")?;
            tracing::info!(%ip, removed = network.unban_runtime_ip(ip), "runtime IP ban updated");
        }
        "worldw2" | "w2" => crate::command::world::diagnostics(arguments, world_w2)?,
        "worldstats" => crate::command::world::diagnostics(&format!("stats {arguments}"), world_w2)?,
        "memory" => {
            match arguments.trim().to_ascii_lowercase().as_str() {
                "" | "inspect" => tracing::info!(report = %crate::command::memory::inspect_text(world_w2, None)?, "memory snapshot"),
                #[cfg(feature = "debug")]
                "dump" => {
                    let path = crate::command::memory::dump(world_w2, None)?;
                    tracing::info!(path = %path.display(), "memory snapshot written");
                }
                _ => bail!("usage: memory {}", if cfg!(feature = "debug") { "<inspect|dump>" } else { "inspect" }),
            }
        }
        "assets" => tracing::info!(
            sources = world_w1.assets.source_count(),
            assets = world_w1.assets.asset_count(),
            digest = %world_w1.assets.digest_hex(),
            materials = world_w1.root.material_count(),
            biomes = world_w1.root.biome_count(),
            species = world_w1.root.species_count(),
            items = world_w1.root.item_count(),
            object_items = world_w1.root.item_database_report().object_items,
            json_cache_entries = world_w1.assets.json_cache_entries(),
            json_cache_limit = world_w1.assets.maximum_json_cache_entries(),
            "RustRoot asset statistics"
        ),
        "sysreport" => {
            match arguments.trim().to_ascii_lowercase().as_str() {
                "memory" => crate::command::memory::print(world_w1, world_w2)?,
                "worlds" | "worlds informative" => crate::command::world::diagnostics("stats", world_w2)?,
                "network" => {
                    let value = network.snapshot();
                    tracing::info!(
                        active = value.active_connections,
                        accepted = value.accepted_connections,
                        rejected = value.rejected_connections,
                        rx_bytes = value.received_bytes,
                        tx_bytes = value.sent_bytes,
                        "network report"
                    );
                }
                "threads" => {
                    let value = metrics.snapshot();
                    tracing::info!(tracked_async_tasks = value.tracked_async_tasks, "thread report");
                }
                "" | "all" => {
                    crate::command::memory::print(world_w1, world_w2)?;
                    let value = metrics.snapshot();
                    tracing::info!(
                        players = value.players,
                        connections = value.active_tcp_connections,
                        tracked_async_tasks = value.tracked_async_tasks,
                        "combined pure-Rust system report"
                    );
                }
                other => bail!("unknown sysreport mode '{other}'; use all, threads, worlds, network, or memory"),
            }
        }
        "metrics" => {
            let value = metrics.snapshot();
            let worlds = metrics.aggregate_worlds();
            if cfg!(feature = "debug") {
                tracing::info!(report = %metrics.write_report()?.display(), "PerformanceReport written");
            }
            tracing::info!(
                players = value.players,
                active_worlds = value.active_worlds,
                connections = value.active_tcp_connections,
                accepted = value.accepted_connections,
                rejected = value.rejected_connections,
                rx_bytes = value.received_bytes,
                tx_bytes = value.sent_bytes,
                tasks = value.tracked_async_tasks,
                average_world_tps = worlds.average_target_tps,
                minimum_world_tps = worlds.minimum_target_tps,
                worst_p95_tick_ms = worlds.maximum_p95_tick_milliseconds,
                maximum_scheduler_lag_ms = worlds.maximum_scheduler_lag_milliseconds,
                catchup_limit_hits = worlds.catchup_limit_hits,
                dropped_tick_debt = worlds.dropped_tick_debt,
                "unified MetricsAPI snapshot"
            );
        },
        other => bail!("unknown pure-Rust console command '{other}'; use help"),
    }
    Ok(ConsoleAction::Continue)
}
