//! Process-wide command metadata and permission registry.
//!
//! Execution remains in the owning service, but every command surface obtains
//! canonical names, aliases, usage, subcommands and permissions from here.
//! This prevents player, console and plugin admission paths from drifting.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{OnceLock, RwLock},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandSurface {
    Player,
    Console,
    Both,
}

impl CommandSurface {
    pub const fn admits_player(self) -> bool {
        matches!(self, Self::Player | Self::Both)
    }

    pub const fn admits_console(self) -> bool {
        matches!(self, Self::Console | Self::Both)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandPermission {
    Everyone,
    Administrator,
    Named(&'static str),
}

#[derive(Debug, Clone, Copy)]
pub struct SubcommandSpec {
    pub path: &'static str,
    pub usage: &'static str,
    pub summary: &'static str,
}

#[derive(Debug, Clone, Copy)]
pub struct CommandSpec {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub usage: &'static str,
    pub summary: &'static str,
    pub surface: CommandSurface,
    pub permission: CommandPermission,
    pub subcommands: &'static [SubcommandSpec],
}

const FIND_SUBCOMMANDS: &[SubcommandSpec] = &[
    SubcommandSpec { path: "dungeon", usage: "/find dungeon [name]", summary: "Locate the nearest committed dungeon placement." },
    SubcommandSpec { path: "dungeon nearest", usage: "/find dungeon nearest [name]", summary: "Locate the nearest committed placement explicitly." },
    SubcommandSpec { path: "dungeon closest", usage: "/find dungeon closest [name]", summary: "Alias of the nearest-placement query." },
    SubcommandSpec { path: "dungeon list", usage: "/find dungeon list [name]", summary: "List exact placed-dungeon counts on the current planet." },
    SubcommandSpec { path: "dungeon count", usage: "/find dungeon count [name]", summary: "Count committed placements, optionally filtered by dungeon name." },
    SubcommandSpec { path: "dungeon next", usage: "/find dungeon next [name]", summary: "Locate the second-nearest committed placement." },
    SubcommandSpec { path: "dungeon longest", usage: "/find dungeon longest [name]", summary: "Locate the placement with the greatest wrapped horizontal span." },
    SubcommandSpec { path: "dungeon available", usage: "/find dungeon available [prefix]", summary: "List asset-defined dungeon names accepted by the locator." },
];

const ITEM_SUBCOMMANDS: &[SubcommandSpec] = &[
    SubcommandSpec { path: "inventory", usage: "/item inventory", summary: "Inspect the persistent Flux Player inventory ledger." },
    SubcommandSpec { path: "config", usage: "/item config <item> [count] [parameters-json]", summary: "Resolve an item through the compiled ItemDatabase and Lua builder." },
    SubcommandSpec { path: "give", usage: "/item give <item> [count] [parameters-json]", summary: "Grant item stacks transactionally and send exact GiveItem packets." },
    SubcommandSpec { path: "recipes", usage: "/item recipes <output-item>", summary: "List compiled recipes for an output item." },
    SubcommandSpec { path: "craft", usage: "/item craft <output-item> [count] [group ...]", summary: "Craft through known blueprints and the persistent inventory ledger." },
    SubcommandSpec { path: "use", usage: "/item use <blueprint|codex|unlock-item> [parameters-json]", summary: "Activate generated blueprint, codex, or unlock-item behavior." },
    SubcommandSpec { path: "treasure", usage: "/item treasure <pool> [level] [seed]", summary: "Generate deterministic treasure and grant it transactionally." },
    SubcommandSpec { path: "drops", usage: "/item drops <list|spawn|pickup|remove> ...", summary: "Inspect and mutate live persistent ItemDrop entities." },
    SubcommandSpec { path: "containers", usage: "/item containers <list|create|show|put|take|remove> ...", summary: "Inspect and mutate persistent container and treasure state." },
];

const SPECTATOR_SUBCOMMANDS: &[SubcommandSpec] = &[
    SubcommandSpec { path: "flyspeed", usage: "/spectator flyspeed <0.05..32>", summary: "Set spectator movement policy speed." },
];

const WEATHER_SUBCOMMANDS: &[SubcommandSpec] = &[
    SubcommandSpec { path: "info", usage: "/weather info", summary: "Inspect current Vanilla weather, intensity, wind and override state." },
    SubcommandSpec { path: "set", usage: "/weather set [weather] [durationTicks]", summary: "List or apply an administrative weather override; use natural to resume Vanilla selection." },
];

const MEMORY_SUBCOMMANDS: &[SubcommandSpec] = &[
    SubcommandSpec { path: "inspect", usage: "/memory inspect", summary: "Inspect process RSS and retained World/entity memory ownership." },
    #[cfg(feature = "debug")]
    SubcommandSpec { path: "dump", usage: "memory dump", summary: "Write a detailed JSON memory snapshot (console only)." },
];


const WORLD_W2_SUBCOMMANDS: &[SubcommandSpec] = &[
    SubcommandSpec { path: "list", usage: "worldw2 list", summary: "List Rust-owned Worlds." },
    SubcommandSpec { path: "info", usage: "worldw2 info [world]", summary: "Show one World's authority and storage state." },
    SubcommandSpec { path: "stats", usage: "worldw2 stats [world]", summary: "Show runtime and persistence counters." },
    SubcommandSpec { path: "flush", usage: "worldw2 flush [world]", summary: "Flush dirty World state." },
    SubcommandSpec { path: "validate", usage: "worldw2 validate [world]", summary: "Validate Rust World persistence." },
];


const SYSREPORT_SUBCOMMANDS: &[SubcommandSpec] = &[
    SubcommandSpec { path: "all", usage: "sysreport all", summary: "Show the combined runtime report." },
    SubcommandSpec { path: "threads", usage: "sysreport threads", summary: "Show tracked asynchronous tasks and World execution activity." },
    SubcommandSpec { path: "worlds", usage: "sysreport worlds", summary: "Show active World and TPS metrics." },
    SubcommandSpec { path: "network", usage: "sysreport network", summary: "Show connection and traffic metrics." },
    SubcommandSpec { path: "memory", usage: "sysreport memory", summary: "Show process RSS and bounded World/entity memory ownership." },
];

const COMMANDS: &[CommandSpec] = &[
    CommandSpec { name: "help", aliases: &[], usage: "/help [command [subcommand]]", summary: "List admitted commands or explain a command path.", surface: CommandSurface::Both, permission: CommandPermission::Everyone, subcommands: &[] },
    CommandSpec { name: "find", aliases: &[], usage: "/find dungeon [nearest|closest|list|count|next|longest|available] [name]", summary: "Find generated World structures.", surface: CommandSurface::Both, permission: CommandPermission::Everyone, subcommands: FIND_SUBCOMMANDS },
    CommandSpec { name: "item", aliases: &["items"], usage: "/item <inventory|config|give|recipes|craft|use|treasure|drops|containers> ...", summary: "Administer the typed Item, Recipe, Treasure, inventory, ItemDrop and container services.", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: ITEM_SUBCOMMANDS },
    CommandSpec { name: "admin", aliases: &[], usage: "admin <nickname|uuid>", summary: "Console/RCON only: grant administrator mode to a connected Player.", surface: CommandSurface::Console, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "deadmin", aliases: &[], usage: "deadmin <nickname|uuid>", summary: "Console/RCON only: revoke administrator mode for this session.", surface: CommandSurface::Console, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "version", aliases: &[], usage: "/version", summary: "Show which Flux this is: number, commit, platform.", surface: CommandSurface::Both, permission: CommandPermission::Everyone, subcommands: &[] },
    CommandSpec { name: "whereami", aliases: &[], usage: "/whereami", summary: "Show the current Rust session and World route.", surface: CommandSurface::Player, permission: CommandPermission::Everyone, subcommands: &[] },
    #[cfg(feature = "debug")]
    CommandSpec { name: "inspect", aliases: &[], usage: "/inspect [x y] [radius]", summary: "Debug: tile, liquid, dungeon, protection, World edge parameters and nearby entities.", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: &[] },
    #[cfg(feature = "debug")]
    CommandSpec { name: "worldmap", aliases: &[], usage: "/worldmap [x0 y0 x1 y1]", summary: "Debug: write the current World's tiles as reports/WorldMap-<world>.bmp.", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: &[] },
    #[cfg(feature = "debug")]
    CommandSpec { name: "selftest", aliases: &[], usage: "/selftest [monster|npc|stagehand|all] [seconds] [filter]", summary: "Debug: spawn every entity type near you in waves and write SelfTest.md.", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "tp", aliases: &["warp"], usage: "/tp <spawn|ship|OwnShip|Return|OrbitedWorld|player:<name>|world-id[=x.y|=x|=uniqueId]>", summary: "Warp like Vanilla /warp (parseWarpAction).", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "spawnvehicle", aliases: &[], usage: "/spawnvehicle <name> [parameters]", summary: "Spawn a vehicle at your aim (Vanilla /spawnvehicle).", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "spawnstagehand", aliases: &[], usage: "/spawnstagehand <type> [parameters]", summary: "Spawn a stagehand at your position (Vanilla /spawnstagehand).", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "spawnitem", aliases: &[], usage: "/spawnitem <item> [count] [parameters] [level] [seed]", summary: "Drop an item at your position (Vanilla /spawnitem).", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "timewarp", aliases: &[], usage: "/timewarp <seconds>", summary: "Move the universe clock forward (Vanilla /timewarp).", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "setdungeonid", aliases: &[], usage: "/setdungeonid <dungeonId>", summary: "Set the dungeon id of the tile you aim at (Vanilla /setdungeonid).", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "setspawnpoint", aliases: &[], usage: "/setspawnpoint", summary: "Make where you stand this World's player start (Vanilla /setspawnpoint).", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "spawntreasure", aliases: &[], usage: "/spawntreasure <pool> [level]", summary: "Drop a treasure pool at your aim (Vanilla /spawntreasure).", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "spawnmonster", aliases: &[], usage: "/spawnmonster <type> [level] [parameters]", summary: "Spawn a monster at your aim (Vanilla /spawnmonster).", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "spawnnpc", aliases: &[], usage: "/spawnnpc <species> <type> [level] [seed] [overrides]", summary: "Spawn an NPC at your aim (Vanilla /spawnnpc).", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "clearstagehand", aliases: &[], usage: "/clearstagehand", summary: "Remove stagehands at your aim (Vanilla /clearstagehand).", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "kick", aliases: &[], usage: "/kick <$cid|$$uuid|nick> [reason]", summary: "Disconnect a player (Vanilla /kick).", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "unbanip", aliases: &[], usage: "/unbanip <ip>", summary: "Remove an IP ban (Vanilla /unbanip).", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "unbanuuid", aliases: &[], usage: "/unbanuuid <uuid>", summary: "Remove a UUID ban (Vanilla /unbanuuid).", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "spawnliquid", aliases: &[], usage: "/spawnliquid <liquid> [quantity]", summary: "Place liquid where you stand.", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "warprandom", aliases: &[], usage: "/warprandom <world type>", summary: "Warp to a random celestial World of a type (e.g. garden, asteroids).", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "serverwhoami", aliases: &[], usage: "/serverwhoami", summary: "Show your name and admin state.", surface: CommandSurface::Player, permission: CommandPermission::Everyone, subcommands: &[] },
    CommandSpec { name: "whereis", aliases: &[], usage: "/whereis <player>", summary: "Show a Player's current World.", surface: CommandSurface::Player, permission: CommandPermission::Everyone, subcommands: &[] },
    CommandSpec { name: "enablespawning", aliases: &[], usage: "/enablespawning", summary: "Enable monster spawning on this World.", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "disablespawning", aliases: &[], usage: "/disablespawning", summary: "Disable monster spawning on this World.", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "setuniverseflag", aliases: &[], usage: "/setuniverseflag <flag>", summary: "Set a universe flag (and run its actions).", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "resetuniverseflags", aliases: &[], usage: "/resetuniverseflags", summary: "Clear every universe flag.", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "placedungeon", aliases: &[], usage: "/placedungeon <dungeon> [x,y]", summary: "Force-place a dungeon at a position (default: where you stand).", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "settileprotection", aliases: &[], usage: "/settileprotection <dungeonId> <protected>", summary: "Protect or unprotect a dungeon id's tiles.", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "entities", aliases: &[], usage: "/entities", summary: "Show Rust entity-arena counters for the current World.", surface: CommandSurface::Player, permission: CommandPermission::Everyone, subcommands: &[] },
    CommandSpec { name: "spawnentity", aliases: &[], usage: "/spawnentity <list|npc|monster> [type] [x y]", summary: "Inspect or create admitted server-mastered entities.", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "pvp", aliases: &[], usage: "/pvp [on|off|toggle]", summary: "Toggle your PvP team (refused when the server or World disables PvP).", surface: CommandSurface::Player, permission: CommandPermission::Everyone, subcommands: &[] },
    CommandSpec { name: "combat", aliases: &[], usage: "/combat [info|pvp|damage|playerdamage|entitydamage] [on|off]", summary: "Show or set the current World's combat switches.", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "ghost", aliases: &[], usage: "/ghost [on|off|toggle]", summary: "Configure the Player damage-immunity policy.", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "spectator", aliases: &[], usage: "/spectator [on|off|toggle]", summary: "Configure spectator policy.", surface: CommandSurface::Player, permission: CommandPermission::Administrator, subcommands: SPECTATOR_SUBCOMMANDS },
    CommandSpec { name: "setclockspeed", aliases: &[], usage: "/setclockspeed <factor>", summary: "Change the current World clock scale.", surface: CommandSurface::Both, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "setworldspawn", aliases: &["spawnpoint"], usage: "/setworldspawn <x> <y> [--respawn-in-world]", summary: "Set the planet spawn point.", surface: CommandSurface::Both, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "weather", aliases: &[], usage: "/weather <info|set> [weather] [durationTicks]", summary: "Inspect or override the current Vanilla weather authority.", surface: CommandSurface::Both, permission: CommandPermission::Administrator, subcommands: WEATHER_SUBCOMMANDS },
    CommandSpec { name: "memory", aliases: &[], usage: "/memory inspect", summary: "Inspect measured retained memory ownership.", surface: CommandSurface::Both, permission: CommandPermission::Administrator, subcommands: MEMORY_SUBCOMMANDS },
    CommandSpec { name: "plugins", aliases: &["plugin"], usage: "/plugins", summary: "List loaded public Flux plugins.", surface: CommandSurface::Player, permission: CommandPermission::Everyone, subcommands: &[] },
    CommandSpec { name: "plugininfo", aliases: &[], usage: "/plugininfo <name>", summary: "Show one public plugin and its commands.", surface: CommandSurface::Player, permission: CommandPermission::Everyone, subcommands: &[] },
    CommandSpec { name:"ban",aliases:&[],usage:"/ban <nickname|uuid|ip> [reason]",summary:"Persist a permanent ban and disconnect matching players.",surface:CommandSurface::Both,permission:CommandPermission::Administrator,subcommands:&[] },
    CommandSpec { name:"freeze",aliases:&["freze"],usage:"/freeze <player> <10m|1h30m|2d> [reason]",summary:"Persist a temporary ban with an absolute expiry.",surface:CommandSurface::Both,permission:CommandPermission::Administrator,subcommands:&[] },
    CommandSpec { name:"pardon",aliases:&[],usage:"/pardon <nickname|uuid|ip>",summary:"Remove matching permanent/temporary bans.",surface:CommandSurface::Both,permission:CommandPermission::Administrator,subcommands:&[] },
    CommandSpec { name:"list",aliases:&[],usage:"/list players [--world <id>|--group-by-world]",summary:"List connected players and their worlds.",surface:CommandSurface::Both,permission:CommandPermission::Administrator,subcommands:&[] },
    CommandSpec { name:"reloadaccess",aliases:&[],usage:"/reloadaccess",summary:"Validate and atomically reload server access files.",surface:CommandSurface::Both,permission:CommandPermission::Administrator,subcommands:&[] },
    CommandSpec { name:"save",aliases:&[],usage:"save",summary:"Flush all loaded Rust worlds and item services durably.",surface:CommandSurface::Console,permission:CommandPermission::Administrator,subcommands:&[] },
    CommandSpec { name: "storage", aliases: &[], usage: "storage compact", summary: "Compress stored Worlds of older versions.", surface: CommandSurface::Console, permission: CommandPermission::Administrator, subcommands: &[] },
    CommandSpec { name: "status", aliases: &[], usage: "status", summary: "Show runtime authority and network status.", surface: CommandSurface::Console, permission: CommandPermission::Everyone, subcommands: &[] },
    CommandSpec { name: "sessions", aliases: &["connections"], usage: "sessions", summary: "List connected sessions.", surface: CommandSurface::Console, permission: CommandPermission::Everyone, subcommands: &[] },
    CommandSpec { name: "say", aliases: &[], usage: "say <message>", summary: "Broadcast a server message.", surface: CommandSurface::Console, permission: CommandPermission::Everyone, subcommands: &[] },
    CommandSpec { name: "disconnect", aliases: &[], usage: "disconnect <connection-id>", summary: "Disconnect a live session.", surface: CommandSurface::Console, permission: CommandPermission::Everyone, subcommands: &[] },
    CommandSpec { name: "banconn", aliases: &[], usage: "banconn <connection-id>", summary: "Ban a live session IP for this runtime.", surface: CommandSurface::Console, permission: CommandPermission::Everyone, subcommands: &[] },
    CommandSpec { name: "unbanconn", aliases: &[], usage: "unbanconn <ip>", summary: "Remove a runtime IP ban.", surface: CommandSurface::Console, permission: CommandPermission::Everyone, subcommands: &[] },
    CommandSpec { name: "worldw2", aliases: &["w2"], usage: "worldw2 <subcommand>", summary: "Inspect and administer Rust World authority.", surface: CommandSurface::Console, permission: CommandPermission::Everyone, subcommands: WORLD_W2_SUBCOMMANDS },
    CommandSpec { name: "worldstats", aliases: &[], usage: "worldstats [world]", summary: "Show World runtime and persistence counters.", surface: CommandSurface::Console, permission: CommandPermission::Everyone, subcommands: &[] },
    CommandSpec { name: "assets", aliases: &["assetapi"], usage: "assets", summary: "Show resolved RustRoot asset statistics.", surface: CommandSurface::Console, permission: CommandPermission::Everyone, subcommands: &[] },
    CommandSpec { name: "metrics", aliases: &[], usage: "metrics", summary: "Show unified process/World metrics.", surface: CommandSurface::Console, permission: CommandPermission::Everyone, subcommands: &[] },
    CommandSpec { name: "stop", aliases: &["quit", "exit"], usage: "stop", summary: "Stop Flux cleanly.", surface: CommandSurface::Console, permission: CommandPermission::Everyone, subcommands: &[] },
    CommandSpec { name: "reboot", aliases: &["restart"], usage: "reboot", summary: "Restart the Flux process through its supervisor path.", surface: CommandSurface::Console, permission: CommandPermission::Everyone, subcommands: &[] },

    CommandSpec { name: "sysreport", aliases: &[], usage: "sysreport [all|threads|worlds|network|memory]", summary: "Show grouped server diagnostics.", surface: CommandSurface::Console, permission: CommandPermission::Everyone, subcommands: SYSREPORT_SUBCOMMANDS },
];

pub fn all() -> &'static [CommandSpec] {
    COMMANDS
}

pub fn find(name: &str) -> Option<&'static CommandSpec> {
    let normalized = normalize(name).to_ascii_lowercase();
    let normalized = normalized.as_str();
    COMMANDS.iter().find(|spec| {
        spec.name == normalized || spec.aliases.iter().any(|alias| *alias == normalized)
    })
}

/// The words Vanilla's CommandProcessor::adminCheck uses for a refused
/// command ("Insufficient privileges to <words>."). Commands Vanilla does not
/// have answer "use /<command>".
pub fn vanilla_admin_description(command: &str) -> Option<&'static str> {
    Some(match command {
        "tp" | "warp" => "do the space warp again",
        "warprandom" => "warp to random world",
        "timewarp" => "do the time warp again",
        "settileprotection" | "setspawnpoint" => "modify world properties",
        "setdungeonid" => "set dungeon id",
        "spawnitem" | "spawntreasure" => "spawn items",
        "spawnmonster" => "spawn monsters",
        "spawnnpc" => "spawn NPCs",
        "spawnvehicle" => "spawn vehicles",
        "spawnstagehand" => "spawn stagehands",
        "clearstagehand" => "remove stagehands",
        "spawnliquid" => "spawn liquid",
        "kick" => "kick a user",
        "ban" => "ban a user",
        "unbanip" | "unbanuuid" => "unban a user",
        "list" => "list clients",
        "serverreload" => "trigger root reload",
        "eval" => "execute server script",
        "entityeval" => "execute server entity script",
        "enablespawning" => "enable world spawning",
        "disablespawning" => "disable world spawning",
        "placedungeon" => "place dungeons",
        "setuniverseflag" => "set universe flags",
        "resetuniverseflags" => "reset universe flags",
        "addbiomeregion" => "add biome regions",
        "expandbiomeregion" => "expand biome regions",
        "updateplanettype" => "update planet type",
        "setenvironmentbiome" => "update layer environment biome",
        _ => return None,
    })
}

pub fn canonical_name(name: &str) -> Option<&'static str> {
    find(name).map(|spec| spec.name)
}

static PERMISSION_OVERRIDES: OnceLock<RwLock<BTreeMap<&'static str, CommandPermission>>> = OnceLock::new();

fn permission_overrides() -> &'static RwLock<BTreeMap<&'static str, CommandPermission>> {
    PERMISSION_OVERRIDES.get_or_init(|| RwLock::new(BTreeMap::new()))
}

pub fn permission(name: &str) -> Option<CommandPermission> {
    let spec = find(name)?;
    let overrides = permission_overrides()
        .read()
        .expect("command permission registry lock poisoned");
    Some(overrides.get(spec.name).copied().unwrap_or(spec.permission))
}

/// Override one command's admission policy for the current process. Aliases
/// resolve to the same canonical entry, so permission changes cannot drift
/// between `/command` and `/alias` paths.
pub fn set_permission(name: &str, permission: CommandPermission) -> bool {
    let Some(spec) = find(name) else { return false; };
    permission_overrides()
        .write()
        .expect("command permission registry lock poisoned")
        .insert(spec.name, permission);
    true
}

pub fn clear_permission_override(name: &str) -> bool {
    let Some(spec) = find(name) else { return false; };
    permission_overrides()
        .write()
        .expect("command permission registry lock poisoned")
        .remove(spec.name)
        .is_some()
}

pub fn names_for_player() -> Vec<&'static str> {
    COMMANDS.iter().filter(|spec| spec.surface.admits_player()).map(|spec| spec.name).collect()
}

pub fn names_for_console() -> Vec<&'static str> {
    COMMANDS.iter().filter(|spec| spec.surface.admits_console()).map(|spec| spec.name).collect()
}

pub fn reserved_names() -> BTreeSet<&'static str> {
    let mut names = BTreeSet::new();
    for spec in COMMANDS {
        names.insert(spec.name);
        names.extend(spec.aliases.iter().copied());
    }
    names
}

pub fn help(topic: &str, player_surface: bool) -> Option<String> {
    let topic = topic.trim().trim_start_matches('/').to_ascii_lowercase();
    if topic.is_empty() {
        let mut names = if player_surface { names_for_player() } else { names_for_console() };
        names.sort_unstable();
        return Some(format!(
            "Available commands: {}\nUse /help <command> or /help <command> <subcommand> for details.",
            names.into_iter().map(|name| format!("/{name}")).collect::<Vec<_>>().join(", ")
        ));
    }

    let mut words = topic.split_whitespace();
    let root = words.next()?;
    let spec = find(root)?;
    if player_surface && !spec.surface.admits_player() {
        return None;
    }
    if !player_surface && !spec.surface.admits_console() {
        return None;
    }
    let tail = words.collect::<Vec<_>>().join(" ");
    if !tail.is_empty() {
        let normalized_tail = normalize_path(&tail);
        if let Some(subcommand) = spec.subcommands.iter().find(|sub| normalize_path(sub.path) == normalized_tail) {
            return Some(format!("{} — {}", subcommand.usage, subcommand.summary));
        }
        return Some(format!(
            "Unknown /{} subcommand '{}'. Available: {}",
            spec.name,
            tail,
            spec.subcommands.iter().map(|sub| sub.path).collect::<Vec<_>>().join(", ")
        ));
    }

    let mut value = format!("{} — {}", spec.usage, spec.summary);
    if !spec.subcommands.is_empty() {
        value.push_str("\nSubcommands:\n");
        for subcommand in spec.subcommands {
            value.push_str(&format!("  {} — {}\n", subcommand.usage, subcommand.summary));
        }
        value.pop();
    }
    Some(value)
}

fn normalize(value: &str) -> &str {
    value.trim().trim_start_matches('/')
}

fn normalize_path(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase()
}
