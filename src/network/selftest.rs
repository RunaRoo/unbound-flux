//! `/selftest` (debug feature): every Monster / NPC / Stagehand type is
//! spawned near the admin in waves; after `seconds` of simulation each one
//! is classified and removed. The grouped result lands in
//! `<reports>/SelfTest.md` together with the Lua errors raised meanwhile.
//! (`/debug` itself is a Vanilla client-side command, hence the name.)

use crate::session::{ConnectionId, SessionHub};
use crate::starbound_lua::gameplay::report;
use crate::world::runtime::selftest::SelftestOutcome;
use crate::world::w2::W2Services;
use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

static RUNNING: AtomicBool = AtomicBool::new(false);
const WAVE: usize = 16;

pub fn start(id: ConnectionId, arguments: &str, sessions: SessionHub, world_w2: W2Services, reports: PathBuf) -> Result<String> {
    let mut kinds: Vec<&'static str> = Vec::new();
    let mut seconds = 4u64;
    let mut filter = String::new();
    for word in arguments.split_whitespace() {
        match word.to_ascii_lowercase().as_str() {
            "monster" | "monsters" => kinds.push("monster"),
            "npc" | "npcs" => kinds.push("npc"),
            "stagehand" | "stagehands" => kinds.push("stagehand"),
            "all" => kinds.extend(["monster", "npc", "stagehand"]),
            other => match other.parse::<u64>() {
                Ok(value) => seconds = value.clamp(1, 60),
                Err(_) => filter = other.to_owned(),
            },
        }
    }
    if kinds.is_empty() { kinds.extend(["monster", "npc", "stagehand"]); }
    let (world, feet) = sessions.player_world_position(id, [0.0, 0.0]).context("no Player position yet")?;
    if RUNNING.swap(true, Ordering::SeqCst) { anyhow::bail!("a selftest is already running"); }
    let mut plan = Vec::new();
    for kind in &kinds {
        let kind_name = *kind;
        let names = world_w2.execute_on_world(&world, move |runtime| Ok(runtime.selftest_names(kind_name)))?;
        plan.extend(names.into_iter().filter(|n| filter.is_empty() || n.contains(&filter)).map(|n| (*kind, n)));
    }
    let total = plan.len();
    let waves = total.div_ceil(WAVE);
    let path = reports.join("SelfTest.md");
    let message = format!("selftest: {total} types in {waves} waves of {seconds}s (~{}s); report -> {}", waves as u64 * seconds, path.display());
    std::thread::Builder::new().name("flux-selftest".into()).spawn(move || {
        let result = run(&world, feet, seconds, plan, &world_w2, &path);
        RUNNING.store(false, Ordering::SeqCst);
        let line = match result {
            Ok(summary) => format!("selftest done: {summary}"),
            Err(error) => format!("selftest failed: {error:#}"),
        };
        let _ = sessions.whisper(id, &line);
    })?;
    Ok(message)
}

fn run(world: &str, center: [f32; 2], seconds: u64, plan: Vec<(&'static str, String)>, world_w2: &W2Services, path: &PathBuf) -> Result<String> {
    let errors_before = report::error_counts();
    let mut outcomes: Vec<SelftestOutcome> = Vec::with_capacity(plan.len());
    for wave in plan.chunks(WAVE) {
        let mut by_kind: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();
        for (kind, name) in wave { by_kind.entry(*kind).or_default().push(name.clone()); }
        let rows = world_w2.execute_on_world(world, move |runtime| {
            let mut rows = Vec::new();
            for (kind, names) in by_kind { rows.extend(runtime.selftest_spawn(kind, &names, center)); }
            Ok(rows)
        })?;
        std::thread::sleep(Duration::from_secs(seconds));
        outcomes.extend(world_w2.execute_on_world(world, move |runtime| runtime.selftest_collect(rows))?);
    }
    let errors_after = report::error_counts();

    let mut counts: BTreeMap<(&str, &str), usize> = BTreeMap::new();
    for o in &outcomes { *counts.entry((o.kind, o.state)).or_default() += 1; }
    let mut doc = String::from("# Flux selftest\n\n");
    let _ = writeln!(doc, "World `{world}`, {} types, {seconds}s each wave.\n\n| Kind | State | Count |\n|---|---|---|", outcomes.len());
    for ((kind, state), n) in &counts { let _ = writeln!(doc, "| {kind} | {state} | {n} |"); }
    for state in ["spawnFailed", "scriptFailed", "knockedOut", "gone"] {
        let rows: Vec<&SelftestOutcome> = outcomes.iter().filter(|o| o.state == state).collect();
        if rows.is_empty() { continue; }
        let _ = writeln!(doc, "\n## {state} ({})\n", rows.len());
        // Group identical details so a shared root cause is one line.
        let mut grouped: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for o in rows { grouped.entry(if state == "spawnFailed" { o.detail.as_str() } else { "" }).or_default().push(format!("{}:{} ({})", o.kind, o.name, o.detail)); }
        for (detail, names) in grouped {
            if !detail.is_empty() { let _ = writeln!(doc, "- **{detail}**"); }
            for name in names { let _ = writeln!(doc, "  - {name}"); }
        }
    }
    let mut new_errors: Vec<((String, String), u64)> = errors_after.into_iter()
        .filter_map(|(key, count)| { let delta = count - errors_before.get(&key).copied().unwrap_or(0).min(count); (delta > 0).then_some((key, delta)) })
        .collect();
    new_errors.sort_by(|a, b| b.1.cmp(&a.1));
    let _ = writeln!(doc, "\n## Lua errors during the run ({})\n", new_errors.len());
    for ((asset, message), count) in &new_errors { let _ = writeln!(doc, "- x{count} `{asset}`: {message}"); }
    if let Some(parent) = path.parent() { let _ = std::fs::create_dir_all(parent); }
    std::fs::write(path, doc).with_context(|| format!("write {}", path.display()))?;
    let summary = counts.iter().map(|((k, s), n)| format!("{k}/{s} {n}")).collect::<Vec<_>>().join(", ");
    Ok(format!("{summary}; {} distinct Lua errors", new_errors.len()))
}

/// `/worldmap [x0 y0 x1 y1]`: BMP of the current World (debug).
pub fn world_map(id: ConnectionId, arguments: &str, sessions: &SessionHub, world_w2: &W2Services, reports: PathBuf) -> Result<String> {
    let (world, _) = sessions.player_world_position(id, [0.0, 0.0]).context("no Player position yet")?;
    let numbers: Vec<i32> = arguments.split_whitespace().filter_map(|w| w.parse().ok()).collect();
    let rect = (numbers.len() == 4).then(|| [numbers[0], numbers[1], numbers[2], numbers[3]]);
    let (width, height, bgr, note) = world_w2.execute_on_world(&world, move |runtime| runtime.debug_tile_map(rect))?;
    let row = (width * 3).div_ceil(4) * 4;
    let size = 54 + row * height;
    let mut file = Vec::with_capacity(size as usize);
    file.extend_from_slice(b"BM");
    for v in [size, 0, 54, 40] { file.extend_from_slice(&v.to_le_bytes()); }
    file.extend_from_slice(&(width as i32).to_le_bytes());
    file.extend_from_slice(&(height as i32).to_le_bytes());
    file.extend_from_slice(&1u16.to_le_bytes());
    file.extend_from_slice(&24u16.to_le_bytes());
    for v in [0u32, row * height, 2835, 2835, 0, 0] { file.extend_from_slice(&v.to_le_bytes()); }
    for y in 0..height as usize {
        let start = y * width as usize * 3;
        file.extend_from_slice(&bgr[start..start + width as usize * 3]);
        file.resize(file.len() + (row - width * 3) as usize, 0);
    }
    let name: String = world.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    let path = reports.join(format!("WorldMap-{name}.bmp"));
    if let Some(parent) = path.parent() { let _ = std::fs::create_dir_all(parent); }
    std::fs::write(&path, file).with_context(|| format!("write {}", path.display()))?;
    Ok(format!("worldmap {width}x{height}, {note} -> {}", path.display()))
}
