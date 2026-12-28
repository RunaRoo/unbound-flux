use crate::{game::{SectorPos, Vec2, WorldGeometry}, world::w2::{DenseTile, W2Services, WorldBackend}, worldgen::DungeonReservationManifest};
use anyhow::{bail, Context, Result};

pub fn execute_console(command: &str, arguments: &str, services: &W2Services) -> Result<bool> {
    match command {
        "find" => {
            let parsed = parse_find_dungeon(arguments, true)?;
            let world = match parsed.world {
                Some(world) => world,
                None => resolve_single_world(services)?,
            };
            let info = services.world_info(&world)?;
            let message = execute_find_dungeon(&world, parsed.query, Vec2::new(info.spawn[0], info.spawn[1]), services)?;
            tracing::info!(world = %world, result = %message, "structure locator result");
            Ok(true)
        }
        "setclockspeed" => {
            let parsed = parse_clock(arguments)?;
            let world = match parsed.world {
                Some(world) => world,
                None => resolve_single_world(services)?,
            };
            let result = services.set_clock_scale_for_world(&world, parsed.scale)?;
            tracing::info!(
                world = %result.info.world,
                clock_scale = result.info.clock_scale,
                backend = ?result.backend,
                generation = result.generation,
                principal = "console-root",
                "world clock scale changed"
            );
            Ok(true)
        }
        "setworldspawn" | "spawnpoint" => {
            let parsed = parse_spawn(arguments, false)?;
            let world = match parsed.world {
                Some(world) => world,
                None => resolve_single_world(services)?,
            };
            let position = parsed
                .position
                .ok_or_else(|| anyhow::anyhow!("console usage: setworldspawn <x> <y> [--world <world-id>] [--respawn-in-world]"))?;
            let result = services.set_spawn_for_world(&world, position, parsed.respawn_in_world)?;
            tracing::info!(
                world = %result.info.world,
                x = result.info.spawn[0],
                y = result.info.spawn[1],
                respawn_in_world = result.info.respawn_in_world,
                backend = ?result.backend,
                generation = result.generation,
                principal = "console-root",
                "world spawn changed"
            );
            Ok(true)
        }
        "weather" => {
            let parsed = parse_weather(arguments, true)?;
            let world = match parsed.world { Some(world) => world, None => resolve_single_world(services)?, };
            let message = execute_weather_action(&world, parsed.action, services)?;
            tracing::info!(world = %world, result = %message, principal = "console-root", "World weather command");
            Ok(true)
        }
        _ => Ok(false),
    }
}

pub fn execute_player(
    command: &str,
    arguments: &str,
    world: &str,
    origin: Option<Vec2<f32>>,
    services: &W2Services,
) -> Result<Option<String>> {
    match command {
        "find" => {
            let parsed = parse_find_dungeon(arguments, false)?;
            if parsed.world.is_some() {
                bail!("in-game usage: /find dungeon [nearest|closest|list|count|next|longest|available] [name]");
            }
            let fallback = services.world_info(world)?.spawn;
            let origin = origin.unwrap_or_else(|| Vec2::new(fallback[0], fallback[1]));
            Ok(Some(execute_find_dungeon(world, parsed.query, origin, services)?))
        }
        "setclockspeed" => {
            let parsed = parse_clock(arguments)?;
            if parsed.world.is_some() {
                bail!("in-game usage: /setclockspeed <factor>");
            }
            let result = services.set_clock_scale_for_world(world, parsed.scale)?;
            Ok(Some(format!(
                "World clock speed is now {:.3}x ({})",
                result.info.clock_scale,
                backend_label(result.backend)
            )))
        }
        "setworldspawn" | "spawnpoint" => {
            let parsed = parse_spawn(arguments, true)?;
            if parsed.world.is_some() {
                bail!("in-game usage: /setworldspawn [x y] [--respawn-in-world]");
            }
            let position = parsed.position.ok_or_else(|| anyhow::anyhow!(
                "Rust Player position decoding is not complete; supply explicit x and y coordinates"
            ))?;
            let result = services.set_spawn_for_world(world, position, parsed.respawn_in_world)?;
            Ok(Some(format!(
                "World spawn set to {:.2}, {:.2} ({})",
                result.info.spawn[0],
                result.info.spawn[1],
                backend_label(result.backend)
            )))
        }
        "weather" => {
            let parsed = parse_weather(arguments, false)?;
            if parsed.world.is_some() {
                bail!("in-game usage: /weather <info|set> ...");
            }
            Ok(Some(execute_weather_action(world, parsed.action, services)?))
        }
        _ => Ok(None),
    }
}



#[derive(Debug, Clone)]
enum DungeonFindQuery {
    Nearest(Option<String>),
    Next(Option<String>),
    Longest(Option<String>),
    List(Option<String>),
    Count(Option<String>),
    Available(Option<String>),
}

#[derive(Debug)]
struct ParsedFindDungeon {
    world: Option<String>,
    query: DungeonFindQuery,
}

fn parse_find_dungeon(arguments: &str, allow_world: bool) -> Result<ParsedFindDungeon> {
    let mut tokens = arguments.split_whitespace().peekable();
    let family = tokens.next().unwrap_or("").to_ascii_lowercase();
    if family != "dungeon" && family != "dungeons" {
        bail!("usage: /find dungeon [nearest|closest|list|count|next|longest|available] [name]");
    }
    let mut remaining = Vec::new();
    let mut world = None;
    while let Some(token) = tokens.next() {
        if token == "--world" {
            if !allow_world {
                bail!("--world is console-only");
            }
            world = Some(tokens.next().context("--world requires a World id")?.to_owned());
        } else {
            remaining.push(token.to_owned());
        }
    }
    let action = remaining.first().map(String::as_str).unwrap_or("").to_ascii_lowercase();
    let (action, name_start) = match action.as_str() {
        "nearest" | "closest" | "list" | "count" | "next" | "longest" | "available" => {
            (action.as_str(), 1usize)
        }
        _ => ("nearest", 0usize),
    };
    let name = if remaining.len() > name_start {
        Some(remaining[name_start..].join(" "))
    } else {
        None
    };
    let query = match action {
        "list" => DungeonFindQuery::List(name),
        "count" => DungeonFindQuery::Count(name),
        "next" => DungeonFindQuery::Next(name),
        "longest" => DungeonFindQuery::Longest(name),
        "available" => DungeonFindQuery::Available(name),
        "nearest" | "closest" => DungeonFindQuery::Nearest(name),
        _ => unreachable!("find dungeon action was normalized above"),
    };
    Ok(ParsedFindDungeon { world, query })
}

fn execute_find_dungeon(
    world: &str,
    query: DungeonFindQuery,
    origin: Vec2<f32>,
    services: &W2Services,
) -> Result<String> {
    if let DungeonFindQuery::Available(prefix) = &query {
        let prefix = prefix.as_deref().unwrap_or_default().to_ascii_lowercase();
        let mut names = services
            .root()
            .worldgen()
            .dungeons()
            .names()
            .filter(|name| prefix.is_empty() || name.to_ascii_lowercase().starts_with(&prefix))
            .map(str::to_owned)
            .collect::<Vec<_>>();
        names.sort_by_key(|name| name.to_ascii_lowercase());
        if names.is_empty() {
            return Ok(if prefix.is_empty() {
                "No dungeon definitions are available.".to_owned()
            } else {
                format!("No dungeon definition starts with '{prefix}'.")
            });
        }
        return Ok(format!("Available dungeons ({}): {}", names.len(), names.join(", ")));
    }

    let manifest = services
        .generation_manifest(world)?
        .with_context(|| format!("World '{world}' has no generation manifest"))?;
    let geometry = WorldGeometry::new(manifest.world_size[0], manifest.world_size[1]);
    geometry.validate()?;
    let mut placements = manifest
        .dungeon_reservations
        .iter()
        .filter(|reservation| reservation.placed)
        .collect::<Vec<_>>();

    let filter = match &query {
        DungeonFindQuery::Nearest(name)
        | DungeonFindQuery::Next(name)
        | DungeonFindQuery::Longest(name)
        | DungeonFindQuery::List(name)
        | DungeonFindQuery::Count(name) => name.as_deref(),
        DungeonFindQuery::Available(_) => None,
    };
    if let Some(name) = filter.map(str::trim).filter(|name| !name.is_empty()) {
        let needle = name.to_ascii_lowercase();
        placements.retain(|reservation| reservation.name.to_ascii_lowercase() == needle);
    }

    let wants_longest = matches!(&query, DungeonFindQuery::Longest(_));
    let wants_next = matches!(&query, DungeonFindQuery::Next(_));

    match query {
        DungeonFindQuery::List(_) => {
            if placements.is_empty() {
                return Ok("No committed dungeon placements match this query.".to_owned());
            }
            let mut counts = std::collections::BTreeMap::<String, usize>::new();
            for placement in placements {
                *counts.entry(placement.name.clone()).or_default() += 1;
            }
            Ok(format!(
                "Placed dungeons ({} total): {}",
                counts.values().sum::<usize>(),
                counts.into_iter().map(|(name, count)| format!("{name} x{count}")).collect::<Vec<_>>().join(", ")
            ))
        }
        DungeonFindQuery::Count(name) => {
            let label = name.unwrap_or_else(|| "all dungeons".to_owned());
            Ok(format!("Committed placements for {label}: {}", placements.len()))
        }
        DungeonFindQuery::Nearest(_) | DungeonFindQuery::Next(_) | DungeonFindQuery::Longest(_) => {
            if placements.is_empty() {
                return Ok("No committed dungeon placements match this query.".to_owned());
            }
            if wants_longest {
                placements.sort_by(|left, right| {
                    right.horizontal_span.cmp(&left.horizontal_span)
                        .then_with(|| right.modified_tiles.cmp(&left.modified_tiles))
                        .then_with(|| left.name.cmp(&right.name))
                });
            } else {
                placements.sort_by(|left, right| {
                    dungeon_distance_squared(geometry, origin, left)
                        .total_cmp(&dungeon_distance_squared(geometry, origin, right))
                        .then_with(|| left.name.cmp(&right.name))
                });
            }
            let index = usize::from(wants_next);
            let Some(placement) = placements.get(index).copied() else {
                return Ok("There is no next matching dungeon placement on this planet.".to_owned());
            };
            let center = dungeon_center(geometry, placement);
            let dx = geometry.diff_f32(center.x, origin.x);
            let dy = center.y - origin.y;
            let distance = (dx * dx + dy * dy).sqrt();
            Ok(format!(
                "{}: center {:.1}, {:.1}; distance {:.1} tiles; parts {}; modified tiles {}; span {}x{}; dungeon id {}.",
                placement.name,
                center.x,
                center.y,
                distance,
                placement.placed_parts,
                placement.modified_tiles,
                placement.horizontal_span,
                placement.vertical_span,
                placement.dungeon_id,
            ))
        }
        DungeonFindQuery::Available(_) => unreachable!("available handled before manifest lookup"),
    }
}

fn dungeon_center(geometry: WorldGeometry, placement: &DungeonReservationManifest) -> Vec2<f32> {
    if placement.bounding_boxes.is_empty() {
        return Vec2::new(placement.actual_anchor[0] as f32, placement.actual_anchor[1] as f32);
    }
    let anchor_x = placement.actual_anchor[0] as f32;
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for bound in &placement.bounding_boxes {
        let x0 = geometry.nearest_to_f32(anchor_x, bound[0] as f32);
        let width = if bound[2] >= bound[0] {
            (bound[2] - bound[0]) as f32
        } else {
            (geometry.width() as i32 - bound[0] + bound[2]) as f32
        };
        min_x = min_x.min(x0);
        max_x = max_x.max(x0 + width);
        min_y = min_y.min(bound[1] as f32);
        max_y = max_y.max(bound[3] as f32);
    }
    Vec2::new(geometry.xwrap_f32((min_x + max_x) * 0.5), (min_y + max_y) * 0.5)
}

fn dungeon_distance_squared(
    geometry: WorldGeometry,
    origin: Vec2<f32>,
    placement: &DungeonReservationManifest,
) -> f32 {
    let center = dungeon_center(geometry, placement);
    let dx = geometry.diff_f32(center.x, origin.x);
    let dy = center.y - origin.y;
    dx * dx + dy * dy
}

#[derive(Debug)]
enum WeatherAction {
    Info,
    Set { weather: Option<String>, duration_ticks: Option<u64> },
}

#[derive(Debug)]
struct ParsedWeather {
    world: Option<String>,
    action: WeatherAction,
}

fn parse_weather(arguments: &str, allow_world: bool) -> Result<ParsedWeather> {
    let mut tokens = arguments.split_whitespace().peekable();
    let mut world = None;
    let mut positional = Vec::new();
    while let Some(token) = tokens.next() {
        if token == "--world" {
            if !allow_world { bail!("--world is console-only"); }
            world = Some(tokens.next().context("--world requires a World id")?.to_owned());
        } else if token.starts_with("--") {
            bail!("unknown weather option '{token}'");
        } else {
            positional.push(token.to_owned());
        }
    }

    let action = match positional.first().map(String::as_str).unwrap_or("info").to_ascii_lowercase().as_str() {
        "info" => {
            if positional.len() != 1 && !positional.is_empty() { bail!("usage: /weather info"); }
            WeatherAction::Info
        }
        "set" => {
            if positional.len() > 3 { bail!("usage: /weather set [weather] [durationTicks]"); }
            let weather = positional.get(1).cloned();
            let duration_ticks = positional.get(2).map(|value| {
                value.parse::<u64>().with_context(|| format!("weather durationTicks '{value}' must be a positive integer"))
            }).transpose()?;
            if matches!(duration_ticks, Some(0)) { bail!("weather durationTicks must be at least one tick"); }
            WeatherAction::Set { weather, duration_ticks }
        }
        // Preserve the useful old shorthand `/weather rain` while the canonical
        // 0.35.2 syntax remains `/weather set rain`.
        legacy if positional.len() <= 2 => {
            let duration_ticks = positional.get(1).map(|value| {
                value.parse::<u64>().with_context(|| format!("weather durationTicks '{value}' must be a positive integer"))
            }).transpose()?;
            if matches!(duration_ticks, Some(0)) { bail!("weather durationTicks must be at least one tick"); }
            WeatherAction::Set { weather: Some(legacy.to_owned()), duration_ticks }
        }
        _ => bail!("usage: /weather <info|set> [weather] [durationTicks]"),
    };
    Ok(ParsedWeather { world, action })
}

fn execute_weather_action(world: &str, action: WeatherAction, services: &W2Services) -> Result<String> {
    match action {
        WeatherAction::Info => {
            let state = services.weather_snapshot_for_world(world)?;
            Ok(format_weather_info(&state))
        }
        WeatherAction::Set { weather: None, .. } => {
            let state = services.weather_snapshot_for_world(world)?;
            Ok(format_weather_options(&state))
        }
        WeatherAction::Set { weather: Some(weather), duration_ticks } => {
            let state = services.set_weather_override_for_world(world, &weather, duration_ticks)?;
            Ok(format!("{} | {}", format_weather_info(&state), format_weather_options(&state)))
        }
    }
}

fn format_weather_info(state: &crate::world::weather::WeatherSnapshot) -> String {
    let current = state.current.as_deref().unwrap_or("clear");
    let override_label = match (&state.override_weather, state.override_remaining_ticks) {
        (Some(name), Some(ticks)) => format!("{name} ({ticks} ticks remaining)"),
        (Some(name), None) => format!("{name} (persistent)"),
        (None, _) => "natural".to_owned(),
    };
    format!(
        "Weather: {current}; intensity {:.3}; wind {:.3}; statusEffects {}; projectileConfigs {}; override {override_label}",
        state.intensity,
        state.wind,
        if state.status_effects.is_empty() { "none".to_owned() } else { state.status_effects.join(",") },
        state.projectile_configs,
    )
}

fn format_weather_options(state: &crate::world::weather::WeatherSnapshot) -> String {
    let mut names = state.natural_pool.iter().map(|entry| entry.name.to_string()).collect::<Vec<_>>();
    names.sort_by_key(|name| name.to_ascii_lowercase());
    names.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
    if names.is_empty() {
        "Available options: clear, natural (this world's natural weather pool is empty)".to_owned()
    } else {
        format!("Available options: clear, natural, {}", names.join(", "))
    }
}

pub fn diagnostics(arguments: &str, services: &W2Services) -> Result<()> {
    let tokens = arguments.split_whitespace().collect::<Vec<_>>();
    match tokens.first().copied().unwrap_or("validate").to_ascii_lowercase().as_str() {
        "list" | "worlds" => {
            let worlds = services.list_worlds()?;
            if worlds.is_empty() {
                tracing::info!("No Rust-owned Worlds are available");
            }
            let rust_worlds = worlds.iter().filter(|world| world.backend == WorldBackend::Rust).count();
            let loaded_rust_worlds = worlds
                .iter()
                .filter(|world| world.backend == WorldBackend::Rust && world.actor_loaded)
                .count();
            tracing::info!(
                total_worlds = worlds.len(),
                rust_worlds,
                loaded_rust_worlds,
                world_authority = "rust",
                "World authority summary"
            );
            for world in worlds {
                tracing::info!(
                    world = %world.world,
                    backend = ?world.backend,
                    actor_loaded = world.actor_loaded,
                    generation = world.generation,
                    size = %format!("{}x{}", world.width, world.height),
                    loaded_sectors = world.loaded_sectors.len(),
                    persisted_sectors = world.persisted_sectors,
                    clock_scale = world.clock_scale,
                    spawn = %format!("{:.2},{:.2}", world.spawn[0], world.spawn[1]),
                    "World authority"
                );
            }
        }
        "info" => {
            let world = match tokens.get(1) {
                Some(value) => (*value).to_owned(),
                None => resolve_single_world(services)?,
            };
            let info = services.world_info(&world)?;
            tracing::info!(
                world = %info.world,
                backend = ?info.backend,
                actor_loaded = info.actor_loaded,
                generation = info.generation,
                width = info.width,
                height = info.height,
                spawn = %format!("{:.2},{:.2}", info.spawn[0], info.spawn[1]),
                respawn_in_world = info.respawn_in_world,
                clock_scale = info.clock_scale,
                epoch_time = info.epoch_time,
                loaded_sectors = info.loaded_sectors.len(),
                persisted_sectors = info.persisted_sectors,
                "World information"
            );
        }
        "create" => {
            if tokens.len() != 4 {
                bail!("usage: worldw2 create <world-id> <width> <height>");
            }
            let width = tokens[2].parse::<u32>().context("invalid World width")?;
            let height = tokens[3].parse::<u32>().context("invalid World height")?;
            let info = services.create_rust_world(tokens[1], width, height)?;
            tracing::info!(
                world = %info.world,
                width = info.width,
                height = info.height,
                backend = ?info.backend,
                generation = info.generation,
                "created Rust-authoritative World"
            );
        }
        "advance" => {
            if tokens.len() != 3 {
                bail!("usage: worldw2 advance <world> <steps>");
            }
            let steps = tokens[2].parse::<u64>().context("invalid World step count")?;
            let events = services.advance_rust_world(tokens[1], steps)?;
            tracing::info!(
                world = tokens[1],
                steps,
                events = events.len(),
                "Rust World actor advanced"
            );
        }
        "flush" => {
            let world = match tokens.get(1) {
                Some(value) => (*value).to_owned(),
                None => resolve_single_rust_world(services)?,
            };
            let flushed = services.flush_world(&world)?;
            tracing::info!(world = %world, flushed_sectors = flushed, "Rust World flush completed");
        }
        "tile" => {
            match tokens.get(1).copied() {
                Some("get") if tokens.len() == 6 => {
                    let sector_x = tokens[3].parse::<i32>().context("invalid sector x")?;
                    let sector_y = tokens[4].parse::<i32>().context("invalid sector y")?;
                    let tile_index = tokens[5].parse::<u16>().context("invalid tile index")?;
                    let sector = services.sector(tokens[2], SectorPos::new(sector_x, sector_y))?;
                    let tile = sector.tile(tile_index)?;
                    tracing::info!(
                        world = tokens[2],
                        sector_x,
                        sector_y,
                        tile_index,
                        foreground_material = tile.foreground_material,
                        background_material = tile.background_material,
                        foreground_mod = tile.foreground_mod,
                        background_mod = tile.background_mod,
                        collision = tile.collision,
                        dungeon_id = tile.dungeon_id,
                        "Rust World tile"
                    );
                }
                Some("set") if tokens.len() == 8 => {
                    let sector_x = tokens[3].parse::<i32>().context("invalid sector x")?;
                    let sector_y = tokens[4].parse::<i32>().context("invalid sector y")?;
                    let tile_index = tokens[5].parse::<u16>().context("invalid tile index")?;
                    let foreground_material = tokens[6].parse::<u16>().context("invalid foreground material")?;
                    let background_material = tokens[7].parse::<u16>().context("invalid background material")?;
                    services.set_tile(
                        tokens[2],
                        SectorPos::new(sector_x, sector_y),
                        tile_index,
                        DenseTile {
                            foreground_material,
                            background_material,
                            ..DenseTile::default()
                        },
                    )?;
                    tracing::info!(
                        world = tokens[2],
                        sector_x,
                        sector_y,
                        tile_index,
                        foreground_material,
                        background_material,
                        "Rust World tile updated in write-back cache"
                    );
                }
                _ => bail!("usage: worldw2 tile get <world> <sector-x> <sector-y> <tile-index> | worldw2 tile set <world> <sector-x> <sector-y> <tile-index> <foreground> <background>"),
            }
        }
        "stats" | "performance" => {
            let world = match tokens.get(1) {
                Some(value) => (*value).to_owned(),
                None => resolve_single_world(services)?,
            };
            let stats = services.world_stats(&world)?;
            tracing::info!(
                world = %stats.info.world,
                backend = ?stats.info.backend,
                actor_loaded = stats.info.actor_loaded,
                generation = stats.info.generation,
                loaded_sectors = stats.info.loaded_sectors.len(),
                persisted_sectors = stats.storage.persisted_sectors,
                cached_sectors = stats.storage.cached_sectors,
                dirty_sectors = stats.storage.dirty_sectors,
                estimated_cached_bytes = stats.storage.estimated_cached_bytes,
                "World runtime summary"
            );
            if let Some(performance) = stats.performance {
                tracing::info!(
                    world = %performance.world,
                    step = performance.world_step,
                    attached_clients = performance.attached_clients,
                    target_tps = performance.target_tps,
                    measured_tick_steps = performance.measured_tick_steps,
                    last_tick_ms = performance.last_tick_milliseconds,
                    average_tick_ms = performance.average_tick_milliseconds,
                    p95_tick_ms = performance.p95_tick_milliseconds,
                    p99_tick_ms = performance.p99_tick_milliseconds,
                    maximum_tick_ms = performance.maximum_tick_milliseconds,
                    last_tick_utilisation_percent = performance.last_tick_utilisation * 100.0,
                    average_tick_utilisation_percent = performance.average_tick_utilisation * 100.0,
                    p95_tick_utilisation_percent = performance.p95_tick_utilisation * 100.0,
                    p99_tick_utilisation_percent = performance.p99_tick_utilisation * 100.0,
                    maximum_tick_utilisation_percent = performance.maximum_tick_utilisation * 100.0,
                    scheduler_lag_ms = performance.last_scheduler_lag_milliseconds,
                    maximum_scheduler_lag_ms = performance.maximum_scheduler_lag_milliseconds,
                    catchup_ticks = performance.catchup_ticks,
                    catchup_limit_hits = performance.catchup_limit_hits,
                    dropped_tick_debt = performance.dropped_tick_debt,
                    stall_count = performance.stall_count,
                    queue = %format!("{}/{}", performance.queue_depth, performance.queue_capacity),
                    queue_high_water = performance.queue_high_water,
                    processed_commands = performance.processed_commands,
                    command_errors = performance.command_errors,
                    tile_mutations = performance.tile_mutations,
                    sector_cache_hits = performance.sector_cache_hits,
                    sector_cache_misses = performance.sector_cache_misses,
                    storage_flushes = performance.storage_flushes,
                    persisted_sector_writes = performance.persisted_sector_writes,
                    entities = performance.entities,
                    player_entities = performance.player_entities,
                    entity_create_events = performance.entity_create_events,
                    entity_update_events = performance.entity_update_events,
                    entity_destroy_events = performance.entity_destroy_events,
                    entity_rejected_events = performance.entity_rejected_events,
                    "Rust World tick utilisation"
                );
                for phase in &performance.phases {
                    tracing::info!(
                        world = %performance.world,
                        phase = %phase.phase,
                        calls = phase.calls,
                        total_ms = phase.total_milliseconds,
                        last_ms = phase.last_milliseconds,
                        average_ms = phase.average_milliseconds,
                        maximum_ms = phase.maximum_milliseconds,
                        "Rust World phase timing"
                    );
                }
            } else {
                tracing::info!(
                    world = %stats.info.world,
                    "Rust World is stored but not loaded; no live tick samples exist"
                );
            }
        }
        "entities" => {
            let world = match tokens.get(1) {
                Some(value) => (*value).to_owned(),
                None => resolve_single_world(services)?,
            };
            let stats = services.entity_stats(&world)?;
            tracing::info!(
                world = %world,
                entities = stats.entities,
                players = stats.players,
                client_owned = stats.client_owned,
                create_events = stats.create_events,
                update_events = stats.update_events,
                destroy_events = stats.destroy_events,
                rejected_events = stats.rejected_events,
                "Rust World entity arena statistics"
            );
        }
        "sectors" | "storage" => {
            let world = match tokens.get(1) {
                Some(value) => (*value).to_owned(),
                None => resolve_single_world(services)?,
            };
            let stats = services.storage_stats(&world)?;
            tracing::info!(
                world = %stats.world,
                backend = ?stats.backend,
                persisted_sectors = stats.persisted_sectors,
                cached_sectors = stats.cached_sectors,
                pinned_sectors = stats.pinned_sectors,
                dirty_sectors = stats.dirty_sectors,
                metadata_dirty = stats.metadata_dirty,
                estimated_cached_bytes = stats.estimated_cached_bytes,
                evictions = stats.evictions,
                "World storage statistics"
            );
        }
        "validate" | "report" => {}
        other => bail!(
            "usage: worldw2 [validate|list|info [world]|create <world> <width> <height>|advance <world> <steps>|flush [world]|tile get/set ...|storage [world]|stats [world]|entities [world]], unknown action '{other}'"
        ),
    }
    Ok(())
}

struct ClockArguments {
    scale: f32,
    world: Option<String>,
}

fn parse_clock(arguments: &str) -> Result<ClockArguments> {
    let tokens = arguments.split_whitespace().collect::<Vec<_>>();
    let Some(first) = tokens.first() else {
        bail!("usage: setclockspeed <factor> [--world <world-id>]");
    };
    let scale = first.parse::<f32>().context("invalid clock scale")?;
    let mut world = None;
    let mut index = 1;
    while index < tokens.len() {
        match tokens[index] {
            "--world" if index + 1 < tokens.len() => {
                world = Some(tokens[index + 1].to_owned());
                index += 2;
            }
            other => bail!("unknown or incomplete setclockspeed option '{other}'"),
        }
    }
    Ok(ClockArguments { scale, world })
}

struct SpawnArguments {
    position: Option<Vec2<f32>>,
    world: Option<String>,
    respawn_in_world: bool,
}

fn parse_spawn(arguments: &str, allow_current_position: bool) -> Result<SpawnArguments> {
    let tokens = arguments.split_whitespace().collect::<Vec<_>>();
    let mut position = None;
    let mut world = None;
    let mut respawn_in_world = false;
    let mut index = 0;
    if tokens.len() >= 2 && !tokens[0].starts_with("--") && !tokens[1].starts_with("--") {
        position = Some(Vec2::new(
            tokens[0].parse::<f32>().context("invalid spawn x")?,
            tokens[1].parse::<f32>().context("invalid spawn y")?,
        ));
        index = 2;
    } else if !allow_current_position && !tokens.is_empty() && !tokens[0].starts_with("--") {
        bail!("setworldspawn requires both x and y coordinates");
    }
    while index < tokens.len() {
        match tokens[index] {
            "--world" if index + 1 < tokens.len() => {
                world = Some(tokens[index + 1].to_owned());
                index += 2;
            }
            "--respawn-in-world" => {
                respawn_in_world = true;
                index += 1;
            }
            other => bail!("unknown or incomplete setworldspawn option '{other}'"),
        }
    }
    Ok(SpawnArguments {
        position,
        world,
        respawn_in_world,
    })
}

fn resolve_single_world(services: &W2Services) -> Result<String> {
    let worlds = services.list_worlds()?;
    match worlds.as_slice() {
        [world] => Ok(world.world.clone()),
        [] => bail!("no World is available"),
        _ => bail!("multiple Worlds are available; specify --world <world-id>"),
    }
}

fn resolve_single_rust_world(services: &W2Services) -> Result<String> {
    let worlds = services
        .list_worlds()?
        .into_iter()
        .filter(|world| world.backend == WorldBackend::Rust)
        .collect::<Vec<_>>();
    match worlds.as_slice() {
        [world] => Ok(world.world.clone()),
        [] => bail!("no Rust-authoritative World is available"),
        _ => bail!("multiple Rust Worlds are available; specify the World id"),
    }
}

fn backend_label(_backend: WorldBackend) -> &'static str { "Rust authority" }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_parser_accepts_world_selector() {
        let parsed = parse_clock("2.5 --world InstanceWorld:lobby:-").unwrap();
        assert_eq!(parsed.scale, 2.5);
        assert_eq!(parsed.world.as_deref(), Some("InstanceWorld:lobby:-"));
    }

    #[test]
    fn clock_parser_rejects_unknown_options() {
        assert!(parse_clock("2 --bogus").is_err());
        assert!(parse_clock("").is_err());
    }

    #[test]
    fn spawn_parser_supports_current_position_for_players() {
        let parsed = parse_spawn("--respawn-in-world", true).unwrap();
        assert!(parsed.position.is_none());
        assert!(parsed.respawn_in_world);
    }

    #[test]
    fn weather_parser_supports_info_set_and_duration() {
        assert!(matches!(parse_weather("", false).unwrap().action, WeatherAction::Info));
        assert!(matches!(parse_weather("info", false).unwrap().action, WeatherAction::Info));
        match parse_weather("set rain 3600", false).unwrap().action {
            WeatherAction::Set { weather, duration_ticks } => {
                assert_eq!(weather.as_deref(), Some("rain"));
                assert_eq!(duration_ticks, Some(3600));
            }
            _ => panic!("expected weather set action"),
        }
        assert!(parse_weather("set rain 0", false).is_err());
    }

    #[test]
    fn weather_world_selector_is_console_only() {
        let parsed = parse_weather("info --world CelestialWorld:1:2:3:4:5", true).unwrap();
        assert_eq!(parsed.world.as_deref(), Some("CelestialWorld:1:2:3:4:5"));
        assert!(parse_weather("info --world CelestialWorld:1:2:3:4:5", false).is_err());
    }

    #[test]
    fn spawn_parser_validates_coordinate_pairs() {
        assert!(parse_spawn("", false).unwrap().position.is_none());
        assert!(parse_spawn("10", false).is_err());
        let parsed = parse_spawn("10.5 20.25 --world CelestialWorld:1:2:3:4:5", false).unwrap();
        assert_eq!(parsed.position, Some(Vec2::new(10.5, 20.25)));
        assert_eq!(parsed.world.as_deref(), Some("CelestialWorld:1:2:3:4:5"));
    }
}
