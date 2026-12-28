use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::{fs, path::Path};

/// `config/flux.toml` for a new server. Active lines are what admins change
/// most; `# key = value` shows another setting with its default. Tests keep
/// both equal to the defaults below.
pub const DEFAULT_FLUX_CONFIG: &str = r#"# Unbound: Flux configuration
#
# Created when it is missing. A setting behind a hash sign shows its default:
# remove the sign to change it. Settings that are left out use the default too.

[network]
# Port 21025 is Starbound's own. "[::]" listens on IPv4 and IPv6.
bind = "[::]:21025"
max_connections = 1024
# Let players join whose mods differ from the server's.
allow_assets_mismatch = true
# Accounts are like Vanilla's: [network.server_users.<account>] with
# password = "..." and admin = true or false (see the end of this file).
allow_anonymous_connections = true
# Only one of the two lists; they are config/whitelist.json and blocklist.json.
enable_whitelist = false
enable_blacklist = false
# An admin-eligible player switches admin mode with /admin.
allow_admin_commands = true
allow_admin_commands_from_anyone = false
anonymous_connections_are_admin = false
# access_directory = "config"
# shutdown_grace_millis = 5000
# read_buffer_bytes = 65536
# max_wire_packet_bytes = 67108864
# max_decompressed_packet_bytes = 67108864

[engine]
# Vanilla lets players switch PvP on. false makes a peaceful server.
enable_pvp = true
# When a world is overloaded, lower its ticks per second instead of lagging.
allow_throttling = false
# minimum_world_tps = 30.0
# throttling_target_utilisation = 0.97
# throttling_trigger_utilisation = 1.0
# throttling_adjust_interval_millis = 1000
# throttling_max_downshift_tps_per_second = 4.0
# throttling_max_upshift_tps_per_second = 1.0
#
# Below: how much of a world runs. The defaults behave like Vanilla.
# true: only the areas around players are loaded, for as long as Vanilla does.
# vanilla_loaded_area = true
# player_interest, or all (load complete worlds)
# world_loading = "player_interest"
# visible, loaded, all, or disabled
# npc_ticking = "visible"
# freeze, coarse, or full: what happens away from players
# dormant_activity = "freeze"
# dormant_tick_interval_steps = 60
# clustered (one check for neighbours) or per_entity
# entity_culling = "clustered"
# entity_cluster_size_tiles = 16.0
# active_entity_radius = 64.0
# maximum_entity_ticks_per_step = 4096
# maximum_live_wildlife = 2048
# live_spawn_cells_per_step = 2
# live_spawn_entities_per_step = 16
# live_spawn_attempts_per_entity = 65536
# dungeon_placement_retries = 10
# How often `metrics` gets new numbers, and which ticks count as a stall.
# metrics_publish_interval_millis = 1000
# tick_stall_threshold_millis = 16.667

[storage]
# Unsaved changes are written this often.
checkpoint_seconds = 60
# full: safest, most disk writes. batch: safe. os: a power cut may cost the last minute.
durability = "batch"
# How strongly stored worlds are compressed: off, fast (1), default (6),
# best (9), or 1 to 9. "storage compact" in the console converts older worlds.
world_compress = "default"
# Keep stored records in memory, for example "1GiB". Not a limit for all of Flux.
# RamStorage = "off"
# ram_checkpoint_seconds = 600
# writeback_buffer_mb = 16
# stage_interval_millis = 1000

[plugins]
enabled = true
# Plugins may only use the network when this and their own manifest allow it.
allow_network = false
# maximum_hook_millis = 100
# network_timeout_millis = 5000
# network_max_response_bytes = 1048576
# false lists plugins without running them.
# execute = true

[rcon]
# Remote console. Change the token before switching it on.
enabled = false
bind = "127.0.0.1:21026"
token = "change-me"
# max_connections = 8

[logging]
# error, warn, info, debug, or trace
level = "info"
console = true
file = true
# auto, always, or never
# console_color = "auto"
# A new file begins after this many bytes; 0 for never.
# max_file_bytes = 67108864
# source_location = false
# recent_lines = 2000
# callback_history = 512

[crash]
# Crash reports in crashes/, as .zip or plain text.
enabled = true
zip = true
# recent_log_lines = 400
# recent_callbacks = 128

[lua]
# vanilla, openstarbound, xstarbound, or auto
dialect = "vanilla"
# vanilla, lenient, or unsafe_debug
# error_policy = "lenient"
# backend = "auto"

[assets]
# Regular expressions: asset files to leave out, and files that may differ.
# path_ignore = []
# digest_ignore = []
# strict_dependencies = true
# cache_json = true
# maximum_json_cache_entries = 4096

[filesystem]
# Folders, seen from where Flux is started. Worlds, universe and players are
# inside of storage_directory.
# storage_directory = "storage"
# assets_directory = "assets"
# mods_directory = "mods"
# plugins_directory = "plugins"
# logs_directory = "logs"
# crash_directory = "crashes"
# create_missing = true

# [network.server_users.example]
# password = "choose one"
# admin = true
"#;

/// Added to a new `flux.toml` by the builds that know these settings.
const DEVELOPER_CONFIG: &[(bool, &str)] = &[
    (cfg!(feature = "debug"), r#"
[worlds]
# Test the world storage at every start (reports/world-w2.json).
validate_on_start = true
# directory = "storage/flux-worlds"
# sector_cache = 256
# command_queue = 1024
"#),
    (cfg!(feature = "overhauledworldgen"), r#"
[worldgen]
# Open worlds with a tuned generator although its files are missing.
allow-generator-config-mismatch = false
"#),
];

pub fn default_flux_config() -> String {
    DEVELOPER_CONFIG.iter().filter(|(present, _)| *present)
        .fold(DEFAULT_FLUX_CONFIG.to_owned(), |config, (_, section)| config + section)
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct FluxConfig {
    pub provider: ProviderConfig,
    pub filesystem: FilesystemConfig,
    pub assets: AssetsConfig,
    pub worldgen: WorldgenConfig,
    pub engine: EngineConfig,
    pub storage: StorageConfig,
    #[serde(alias = "world_rewrite")]
    pub worlds: WorldsConfig,
    pub network: NetworkConfig,
    pub lua: LuaConfig,
    pub plugins: PluginConfig,
    pub rcon: RconConfig,
    pub logging: LoggingConfig,
    pub crash: CrashConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderConfig {
    pub enabled: bool,
    pub library: String,
    pub boot_config: String,
    pub fully_load: bool,
    pub quiet: bool,
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self { enabled: false, library: "auto".into(),
            boot_config: String::new(), fully_load: false, quiet: true }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageConfig {
    #[serde(rename = "RamStorage", alias = "ram_storage")]
    pub ram_storage: String,
    pub checkpoint_seconds: u64,
    pub ram_checkpoint_seconds: u64,
    pub writeback_buffer_mb: usize,
    pub stage_interval_millis: u64,
    /// "full": fsync every record and its directory; "batch": fsync every
    /// record, each directory once per checkpoint (default); "os": no fsync,
    /// the OS flushes its cache (least SSD wear; a power cut may lose the
    /// last checkpoint). `.bak` copies are kept in every mode.
    pub durability: String,
    /// Compression of stored World data (`world::packed`, zlib): off, fast,
    /// default, best or a level 0-9. Existing files stay readable either way.
    #[serde(default = "default_world_compress")]
    pub world_compress: String,
}
fn default_world_compress() -> String { "default".into() }
impl Default for StorageConfig {
    fn default() -> Self { Self { ram_storage: "off".into(), checkpoint_seconds: 60,
        ram_checkpoint_seconds: 600, writeback_buffer_mb: 16, stage_interval_millis: 1000,
        durability: "batch".into(), world_compress: default_world_compress() } }
}
impl StorageConfig {
    pub fn world_compression(&self) -> Result<Option<u32>> {
        Ok(match self.world_compress.trim().to_ascii_lowercase().as_str() {
            "off" | "false" | "none" | "0" | "" => None,
            "fast" => Some(1),
            "default" | "on" | "true" => Some(6),
            "best" => Some(9),
            other => match other.parse::<u32>() {
                Ok(level) if (1..=9).contains(&level) => Some(level),
                _ => bail!("storage.world_compress must be off, fast, default, best or 1-9 (got '{other}')"),
            },
        })
    }
    pub fn durability(&self) -> Result<crate::world::writeback::Durability> {
        use crate::world::writeback::Durability;
        Ok(match self.durability.trim().to_ascii_lowercase().as_str() {
            "full" => Durability::Full,
            "batch" | "" => Durability::Batch,
            "os" | "none" | "off" => Durability::Os,
            other => bail!("storage.durability must be full, batch or os (got '{other}')"),
        })
    }
    pub fn ram_bytes(&self) -> Result<usize> {
        let value = self.ram_storage.trim().to_ascii_lowercase();
        if matches!(value.as_str(), "off" | "false" | "0" | "disabled") { return Ok(0); }
        let (number, multiplier) = if let Some(n) = value.strip_suffix("gib") { (n, 1024usize.pow(3)) }
            else if let Some(n) = value.strip_suffix("mib") { (n, 1024usize.pow(2)) }
            else if let Some(n) = value.strip_suffix("gb") { (n, 1000usize.pow(3)) }
            else if let Some(n) = value.strip_suffix("mb") { (n, 1000usize.pow(2)) }
            else { bail!("storage.RamStorage requires off or a size such as 1092Mb / 1GiB"); };
        let bytes = number.trim().parse::<usize>().context("invalid RamStorage size")?
            .checked_mul(multiplier).context("RamStorage size overflow")?;
        if bytes < 1024 * 1024 { bail!("RamStorage must be at least 1 MiB"); }
        Ok(bytes)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct FilesystemConfig {
    pub create_missing: bool,
    pub storage_directory: String,
    pub universe_directory: String,
    pub player_directory: String,
    pub assets_directory: String,
    pub mods_directory: String,
    /// When set, these replace `assets_directory` and `mods_directory`
    /// (Vanilla sbinit.config `assetDirectories`; a host program passes the
    /// client's own list).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub asset_directories: Vec<String>,
    pub plugins_directory: String,
    pub logs_directory: String,
    pub crash_directory: String,
    pub reports_directory: String,
    pub worldgen_tuning_directory: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WorldgenConfig {
    #[serde(rename = "allow-generator-config-mismatch")]
    pub allow_generator_config_mismatch: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AssetsConfig {
    pub path_ignore: Vec<String>,
    pub digest_ignore: Vec<String>,
    pub strict_dependencies: bool,
    pub cache_json: bool,
    pub maximum_json_cache_entries: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorldLoadingPolicy {
    PlayerInterest,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NpcTickingPolicy {
    Visible,
    Loaded,
    All,
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DormantActivityPolicy {
    Freeze,
    Coarse,
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntityCullingPolicy {
    Clustered,
    PerEntity,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct EngineConfig {
    #[serde(skip)]
    pub native_monsters: bool,
    pub world_loading: WorldLoadingPolicy,
    pub npc_ticking: NpcTickingPolicy,
    pub dormant_activity: DormantActivityPolicy,
    pub entity_culling: EntityCullingPolicy,
    pub vanilla_loaded_area: bool,
    pub entity_cluster_size_tiles: f32,
    pub active_entity_radius: f32,
    pub maximum_entity_ticks_per_step: usize,
    pub live_spawn_cells_per_step: usize,
    pub live_spawn_entities_per_step: usize,
    pub live_spawn_attempts_per_entity: usize,
    pub maximum_live_wildlife: usize,
    pub dormant_tick_interval_steps: u32,
    #[serde(alias = "allow-throttling")]
    pub allow_throttling: bool,
    pub throttling_target_utilisation: f64,
    pub throttling_trigger_utilisation: f64,
    pub minimum_world_tps: f64,
    pub throttling_adjust_interval_millis: u64,
    pub throttling_max_downshift_tps_per_second: f64,
    pub throttling_max_upshift_tps_per_second: f64,
    pub tick_stall_threshold_millis: f64,
    pub metrics_publish_interval_millis: u64,
    pub dungeon_placement_retries: u32,
    /// Server-wide PvP switch. true = Vanilla (players may enable PvP);
    /// false = peaceful server: PvP teams are refused everywhere.
    pub enable_pvp: bool,
    #[serde(skip)]
    pub storage_stage_interval_millis: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WorldsConfig {
    #[serde(alias = "w2_world_directory")]
    pub directory: String,
    #[serde(alias = "w2_sector_cache")]
    pub sector_cache: usize,
    #[serde(alias = "w1_command_queue")]
    pub command_queue: usize,
    /// Only `debug` builds do it.
    #[serde(alias = "w2_validate_on_start")]
    pub validate_on_start: bool,
}


#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkConfig {
    pub bind: String,
    pub enabled: bool,
    pub read_buffer_bytes: usize,
    pub max_connections: usize,
    pub max_wire_packet_bytes: usize,
    pub max_decompressed_packet_bytes: usize,
    pub allow_assets_mismatch: bool,
    pub strict_packet_validation: bool,
    pub access_directory: String,
    /// Vanilla `serverUsers`: account name -> password + admin flag.
    #[serde(alias="serverUsers")] pub server_users: std::collections::BTreeMap<String, ServerUser>,
    #[serde(alias="allowAnonymousConnections")] pub allow_anonymous_connections: bool,
    #[serde(alias="enable-whitelist")] pub enable_whitelist: bool,
    #[serde(alias="enable-blacklist")] pub enable_blacklist: bool,
    #[serde(alias="allowAdminCommands")] pub allow_admin_commands: bool,
    #[serde(alias="allowAdminCommandsFromAnyone")] pub allow_admin_commands_from_anyone: bool,
    #[serde(alias="anonymousConnectionsAreAdmin")] pub anonymous_connections_are_admin: bool,
    pub shutdown_grace_millis: u64,
}

/// One Vanilla `serverUsers` entry.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerUser {
    #[serde(skip_serializing)] pub password: String,
    pub admin: bool,
}

impl std::fmt::Debug for ServerUser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerUser").field("password", &"<redacted>").field("admin", &self.admin).finish()
    }
}


#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LuaConfig {
    pub backend: String,
    pub dialect: String,
    pub error_policy: String,
}


#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginConfig {
    pub directory: String,
    pub enabled: bool,
    pub execute: bool,
    pub maximum_hook_millis: u64,
    pub allow_network: bool,
    pub network_timeout_millis: u64,
    pub network_max_response_bytes: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RconConfig {
    pub enabled: bool,
    pub bind: String,
    pub token: String,
    pub max_connections: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LoggingConfig {
    pub directory: String,
    pub level: String,
    pub file: bool,
    pub console: bool,
    pub console_color: String,
    pub recent_lines: usize,
    pub callback_history: usize,
    pub max_file_bytes: u64,
    pub source_location: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CrashConfig {
    pub directory: String,
    pub enabled: bool,
    pub zip: bool,
    pub recent_log_lines: usize,
    pub recent_callbacks: usize,
}

impl FilesystemConfig {
    /// Where assets are searched for, lowest priority first.
    pub fn asset_roots(&self) -> Vec<std::path::PathBuf> {
        if self.asset_directories.is_empty() {
            vec![(&self.assets_directory).into(), (&self.mods_directory).into()]
        } else {
            self.asset_directories.iter().map(Into::into).collect()
        }
    }
}

impl Default for FilesystemConfig {
    fn default() -> Self {
        Self {
            create_missing: true,
            storage_directory: "storage".into(),
            universe_directory: "storage/universe".into(),
            player_directory: "storage/player".into(),
            assets_directory: "assets".into(),
            mods_directory: "mods".into(),
            asset_directories: Vec::new(),
            plugins_directory: "plugins".into(),
            logs_directory: "logs".into(),
            crash_directory: "crashes".into(),
            reports_directory: "reports".into(),
            worldgen_tuning_directory: "worldgen_tuning".into(),
        }
    }
}

impl Default for WorldgenConfig {
    fn default() -> Self {
        Self { allow_generator_config_mismatch: false }
    }
}

impl Default for AssetsConfig {
    fn default() -> Self {
        Self {
            path_ignore: Vec::new(),
            digest_ignore: Vec::new(),
            strict_dependencies: true,
            cache_json: true,
            maximum_json_cache_entries: 4096,
        }
    }
}

impl Default for WorldLoadingPolicy {
    fn default() -> Self { Self::PlayerInterest }
}

impl Default for NpcTickingPolicy {
    fn default() -> Self { Self::Visible }
}

impl Default for DormantActivityPolicy {
    fn default() -> Self { Self::Freeze }
}

impl Default for EntityCullingPolicy {
    fn default() -> Self { Self::Clustered }
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            native_monsters: false,
            world_loading: WorldLoadingPolicy::PlayerInterest,
            npc_ticking: NpcTickingPolicy::Visible,
            dormant_activity: DormantActivityPolicy::Freeze,
            entity_culling: EntityCullingPolicy::Clustered,
            vanilla_loaded_area: true,
            entity_cluster_size_tiles: 16.0,
            active_entity_radius: 64.0,
            maximum_entity_ticks_per_step: 4_096,
            live_spawn_cells_per_step: 2,
            live_spawn_entities_per_step: 16,
            live_spawn_attempts_per_entity: 65_536,
            maximum_live_wildlife: 2048,
            dormant_tick_interval_steps: 60,
            allow_throttling: false,
            throttling_target_utilisation: 0.97,
            throttling_trigger_utilisation: 1.0,
            minimum_world_tps: 30.0,
            throttling_adjust_interval_millis: 1_000,
            throttling_max_downshift_tps_per_second: 4.0,
            throttling_max_upshift_tps_per_second: 1.0,
            tick_stall_threshold_millis: 16.667,
            metrics_publish_interval_millis: 1_000,
            dungeon_placement_retries: 10,
            enable_pvp: true,
            storage_stage_interval_millis: 1000,
        }
    }
}

impl Default for WorldsConfig {
    fn default() -> Self {
        Self { directory: "storage/flux-worlds".into(), sector_cache: 256, command_queue: 1024, validate_on_start: true }
    }
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            bind: "[::]:21025".into(),
            enabled: true,
            read_buffer_bytes: 64 * 1024,
            max_connections: 1024,
            max_wire_packet_bytes: 64 * 1024 * 1024,
            max_decompressed_packet_bytes: 64 * 1024 * 1024,
            allow_assets_mismatch: true,
            strict_packet_validation: false,
            access_directory: "config".into(),
            server_users: Default::default(),
            allow_anonymous_connections: true,
            enable_whitelist: false,
            enable_blacklist: false,
            allow_admin_commands: true,
            allow_admin_commands_from_anyone: false,
            anonymous_connections_are_admin: false,
            shutdown_grace_millis: 5_000,
        }
    }
}


impl Default for LuaConfig {
    fn default() -> Self {
        Self {
            backend: "auto".into(),
            dialect: "vanilla".into(),
            error_policy: "lenient".into(),
        }
    }
}


impl Default for PluginConfig {
    fn default() -> Self {
        Self {
            directory: "plugins".into(),
            enabled: true,
            execute: true,
            maximum_hook_millis: 100,
            allow_network: false,
            network_timeout_millis: 5_000,
            network_max_response_bytes: 1024 * 1024,
        }
    }
}

impl Default for RconConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: "127.0.0.1:21026".into(),
            token: "change-me".into(),
            max_connections: 8,
        }
    }
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            directory: "logs".into(),
            level: "info".into(),
            file: true,
            console: true,
            console_color: "auto".into(),
            recent_lines: 2_000,
            callback_history: 512,
            max_file_bytes: 64 * 1024 * 1024,
            source_location: false,
        }
    }
}

impl Default for CrashConfig {
    fn default() -> Self {
        Self {
            directory: "crashes".into(),
            enabled: true,
            zip: true,
            recent_log_lines: 400,
            recent_callbacks: 128,
        }
    }
}

impl FluxConfig {
    pub fn load_or_create(path: &Path) -> Result<Self> {
        if !path.exists() {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("create config directory {}", parent.display()))?;
            }
            fs::write(path, default_flux_config())
                .with_context(|| format!("create default Flux config {}", path.display()))?;
            eprintln!("Created default Flux configuration: {}", path.display());
        }
        Self::load(path)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let source = fs::read_to_string(path)
            .with_context(|| format!("read {}", path.display()))?;
        let mut config: Self = toml::from_str(&source).context("parse Flux config")?;

        // Keep the dedicated runtime directory fields synchronized with the
        // filesystem section when their ordinary defaults are unchanged.
        if config.logging.directory == LoggingConfig::default().directory {
            config.logging.directory = config.filesystem.logs_directory.clone();
        }
        if config.crash.directory == CrashConfig::default().directory {
            config.crash.directory = config.filesystem.crash_directory.clone();
        }
        if config.plugins.directory == PluginConfig::default().directory {
            config.plugins.directory = config.filesystem.plugins_directory.clone();
        }
        config.derive_storage_paths();

        if config.provider.enabled {
            // 0.37 configs were told to set enabled = true. The 0.38 default
            // binary is pure Rust, so ignore the request instead of refusing
            // to start; logging is not initialized yet at this point.
            eprintln!("Flux: [provider] enabled = true ignored: Flux has no external gameplay provider");
            config.provider.enabled = false;
        }

        config.validate()?;
        Ok(config)
    }

    /// The universe, player and World directories live inside
    /// `storage_directory` unless set on their own. While a field is empty or
    /// still holds its built-in default ("storage/<leaf>"), it follows
    /// `storage_directory`. With the default `storage_directory = "storage"`
    /// nothing changes; a server with its own storage (a test harness, a
    /// second instance) no longer reads or writes the Worlds of the
    /// `storage/` folder in the working directory.
    fn derive_storage_paths(&mut self) {
        let storage = self.filesystem.storage_directory.trim_end_matches(['/', '\\']).to_owned();
        let derive = |value: &mut String, leaf: &str| {
            let legacy = format!("storage/{leaf}");
            let trimmed = value.trim().replace('\\', "/");
            if trimmed.is_empty() || trimmed.trim_end_matches('/') == legacy {
                *value = format!("{storage}/{leaf}");
            }
        };
        derive(&mut self.filesystem.universe_directory, "universe");
        derive(&mut self.filesystem.player_directory, "player");
        derive(&mut self.worlds.directory, "flux-worlds");
    }

    fn validate(&self) -> Result<()> {
        self.storage.ram_bytes()?;
        if self.storage.checkpoint_seconds == 0 || self.storage.ram_checkpoint_seconds == 0 || self.storage.stage_interval_millis < 100 || self.storage.writeback_buffer_mb == 0 || self.storage.writeback_buffer_mb > 4096 {
            bail!("invalid storage checkpoint / stage interval / buffer limit");
        }
        if self.filesystem.worldgen_tuning_directory.trim().is_empty() {
            bail!("filesystem.worldgen_tuning_directory cannot be empty");
        }
        if self.worlds.command_queue == 0 {
            bail!("worlds.command_queue must be greater than zero");
        }
        if self.worlds.directory.trim().is_empty() {
            bail!("worlds.directory cannot be empty");
        }
        if self.worlds.sector_cache == 0 {
            bail!("worlds.sector_cache must be greater than zero");
        }
        if self.assets.cache_json && self.assets.maximum_json_cache_entries == 0 {
            bail!("assets.maximum_json_cache_entries must be greater than zero when cache_json is enabled");
        }
        if !self.engine.entity_cluster_size_tiles.is_finite()
            || self.engine.entity_cluster_size_tiles < 1.0
        {
            bail!("engine.entity_cluster_size_tiles must be finite and at least 1");
        }
        if !self.engine.active_entity_radius.is_finite()
            || self.engine.active_entity_radius <= 0.0
        {
            bail!("engine.active_entity_radius must be finite and positive");
        }
        if self.engine.live_spawn_cells_per_step == 0 || self.engine.live_spawn_entities_per_step == 0
            || self.engine.live_spawn_attempts_per_entity == 0 || self.engine.maximum_live_wildlife == 0 {
            bail!("live spawn work and population budgets must be positive");
        }
        if self.engine.maximum_entity_ticks_per_step == 0 {
            bail!("engine.maximum_entity_ticks_per_step must be greater than zero");
        }
        if self.engine.dormant_tick_interval_steps == 0 {
            bail!("engine.dormant_tick_interval_steps must be greater than zero");
        }
        if !(0.10..=1.0).contains(&self.engine.throttling_target_utilisation) {
            bail!("engine.throttling_target_utilisation must be between 0.10 and 1.0");
        }
        if !(self.engine.throttling_target_utilisation..=2.0).contains(&self.engine.throttling_trigger_utilisation) {
            bail!("engine.throttling_trigger_utilisation must be >= target utilisation and <= 2.0");
        }
        if !(1.0..=60.0).contains(&self.engine.minimum_world_tps) {
            bail!("engine.minimum_world_tps must be between 1 and 60");
        }
        if self.engine.throttling_adjust_interval_millis < 100 {
            bail!("engine.throttling_adjust_interval_millis must be at least 100");
        }
        if !self.engine.throttling_max_downshift_tps_per_second.is_finite()
            || self.engine.throttling_max_downshift_tps_per_second <= 0.0
        {
            bail!("engine.throttling_max_downshift_tps_per_second must be finite and > 0");
        }
        if !self.engine.throttling_max_upshift_tps_per_second.is_finite()
            || self.engine.throttling_max_upshift_tps_per_second <= 0.0
        {
            bail!("engine.throttling_max_upshift_tps_per_second must be finite and > 0");
        }
        if !self.engine.tick_stall_threshold_millis.is_finite()
            || self.engine.tick_stall_threshold_millis <= 0.0
        {
            bail!("engine.tick_stall_threshold_millis must be finite and > 0");
        }
        if self.engine.metrics_publish_interval_millis < 100 {
            bail!("engine.metrics_publish_interval_millis must be at least 100");
        }
        if self.engine.dungeon_placement_retries > 10_000 {
            bail!("engine.dungeon_placement_retries must not exceed 10000");
        }
        if self.network.read_buffer_bytes < 1024 {
            bail!("network.read_buffer_bytes must be at least 1024");
        }
        if self.network.read_buffer_bytes > self.network.max_wire_packet_bytes {
            bail!("network.read_buffer_bytes cannot exceed max_wire_packet_bytes");
        }
        if self.network.max_connections == 0 {
            bail!("network.max_connections must be greater than zero");
        }
        if self.network.max_wire_packet_bytes < 1024 {
            bail!("network.max_wire_packet_bytes must be at least 1024");
        }
        if self.network.max_decompressed_packet_bytes < self.network.max_wire_packet_bytes {
            bail!("network.max_decompressed_packet_bytes must be at least max_wire_packet_bytes");
        }
        if self.network.max_decompressed_packet_bytes > 512 * 1024 * 1024 {
            bail!("network.max_decompressed_packet_bytes must not exceed 536870912");
        }
        if !matches!(
            self.logging.console_color.trim().to_ascii_lowercase().as_str(),
            "auto" | "always" | "never" | "on" | "off" | "true" | "false"
        ) {
            bail!("logging.console_color must be auto, always, or never");
        }
        if self.logging.recent_lines < 100 {
            bail!("logging.recent_lines must be at least 100");
        }
        if self.logging.callback_history == 0 {
            bail!("logging.callback_history must be greater than zero");
        }
        if self.logging.max_file_bytes != 0 && self.logging.max_file_bytes < 1024 * 1024 {
            bail!("logging.max_file_bytes must be zero or at least 1048576");
        }
        if self.crash.recent_log_lines > self.logging.recent_lines {
            bail!("crash.recent_log_lines cannot exceed logging.recent_lines");
        }
        if self.crash.recent_callbacks > self.logging.callback_history {
            bail!("crash.recent_callbacks cannot exceed logging.callback_history");
        }
        if !matches!(
            self.lua.backend.to_ascii_lowercase().as_str(),
            "vanilla" | "native" | "native-bridge" | "native_bridge"
                | "rustlua" | "luars" | "rust" | "pure-rust" | "pure_rust"
                | "cpplua" | "puc-lua" | "puc_lua" | "clua" | "mlua" | "c-lua" | "c_lua" | "lua53" | "lua-5.3"
                | "superfast-lua" | "superfastlua" | "superfast" | "luau" | "jit"
                | "pluto" | "xsb-pluto" | "xstarbound-pluto" | "auto"
        ) {
            bail!("lua.backend must be auto, vanilla, rustlua, cpplua, superfast-lua, or pluto");
        }
        if !matches!(
            self.lua.dialect.to_ascii_lowercase().as_str(),
            "auto" | "strict" | "native" | "flux" | "vanilla"
                | "openstarbound" | "open_starbound" | "osb"
                | "xstarbound" | "x_starbound" | "xsb"
        ) {
            bail!("lua.dialect must be vanilla, openstarbound, xstarbound, or auto");
        }
        let lua_dialect = self.lua.dialect.trim().to_ascii_lowercase();
        let lua_backend = self.lua.backend.trim().to_ascii_lowercase();
        if matches!(lua_dialect.as_str(), "xstarbound" | "x_starbound" | "xsb")
            && lua_backend == "auto"
        {
            bail!("lua.dialect=xstarbound with backend=auto needs the Pluto VM, which this build does not have; select another backend explicitly to experiment");
        }
        if !matches!(self.lua.error_policy.to_ascii_lowercase().as_str(), "vanilla" | "lenient" | "unsafe_debug") {
            bail!("lua.error_policy must be vanilla, lenient, or unsafe_debug");
        }
        // Plugins share this exact backend selection with gameplay/mod scripts.
        // Plugin-specific execution policy remains in [plugins], not in a second
        // Lua configuration section.
        if self.plugins.maximum_hook_millis == 0 {
            bail!("plugins.maximum_hook_millis must be greater than zero");
        }
        if self.plugins.network_timeout_millis == 0 {
            bail!("plugins.network_timeout_millis must be greater than zero");
        }
        if self.plugins.network_max_response_bytes == 0 || self.plugins.network_max_response_bytes > 64 * 1024 * 1024 {
            bail!("plugins.network_max_response_bytes must be between 1 and 67108864");
        }
        if self.network.enable_whitelist && self.network.enable_blacklist {
            bail!("network.enable_whitelist and enable_blacklist cannot both be true");
        }
        if let Some(name) = self.network.server_users.keys().find(|name| name.is_empty()) {
            bail!("network.server_users contains an empty account name {name:?}");
        }
        if self.rcon.enabled {
            if self.rcon.max_connections == 0 {
                bail!("rcon.max_connections must be greater than zero");
            }
            if self.rcon.token.trim().is_empty() || self.rcon.token == "change-me" {
                bail!("rcon.token must be changed before RCON is enabled");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ram_storage_units_and_rejection() {
        let mut storage = StorageConfig::default();
        assert_eq!(storage.ram_bytes().unwrap(),0);
        for (text, bytes) in [("1092Mb",1_092_000_000),("1GiB",1_073_741_824),("16MiB",16_777_216)] {
            storage.ram_storage=text.into(); assert_eq!(storage.ram_bytes().unwrap(),bytes);
        }
        for text in ["1Kb","0Mb","-2Gb","1092","999999999999999999999Gb"] {
            storage.ram_storage=text.into(); assert!(storage.ram_bytes().is_err(),"{text}");
        }
        let config: FluxConfig=toml::from_str("[storage]\nRamStorage='1092Mb'\nram_checkpoint_seconds=120").unwrap();
        config.validate().unwrap(); assert_eq!(config.storage.ram_checkpoint_seconds,120);
    }

    #[test]
    fn embedded_default_config_parses_and_validates() {
        let config: FluxConfig = toml::from_str(DEFAULT_FLUX_CONFIG).unwrap();
        config.validate().unwrap();
        assert!(!config.provider.enabled);
        assert_eq!(config.logging.callback_history, 512);
        assert_eq!(config.logging.console_color, "auto");
        assert_eq!(config.lua.backend, "auto");
        assert_eq!(config.lua.dialect, "vanilla");
        assert_eq!(config.engine.world_loading, WorldLoadingPolicy::PlayerInterest);
        assert_eq!(config.engine.entity_culling, EntityCullingPolicy::Clustered);
        assert_eq!(config.engine.dungeon_placement_retries, 10);
        assert_eq!(config.crash.recent_callbacks, 128);
        assert_eq!(config.filesystem.worldgen_tuning_directory, "worldgen_tuning");
        assert!(!config.worldgen.allow_generator_config_mismatch);
    }

    /// Every setting the new file names exists and shows its true default,
    /// commented out or not.
    #[test]
    fn default_config_shows_the_defaults() {
        let every = default_flux_config().lines()
            .map(|line| match line.strip_prefix("# ") {
                Some(setting) if setting.split_once(" = ").is_some_and(|(key, value)|
                    key.chars().all(|c| c.is_ascii_alphanumeric() || "_-".contains(c)) && !value.contains("choose one")
                    && toml::from_str::<toml::Value>(setting).is_ok()) && !setting.starts_with("admin =") => setting,
                _ => line,
            }).collect::<Vec<_>>().join("\n");
        let shown: toml::Table = toml::from_str(&every).unwrap();
        let defaults = toml::Table::try_from(FluxConfig::default()).unwrap();
        for (section, settings) in &shown {
            for (key, value) in settings.as_table().unwrap() {
                assert_eq!(Some(value), defaults[section].get(key), "[{section}] {key}");
            }
        }
        assert!(shown["engine"].as_table().unwrap().len() > 20, "commented settings were not read");
    }

    /// Files of earlier versions keep working, gone settings included.
    #[test]
    fn older_files_still_load() {
        let config = derived("[server]\nvanilla_library = 'auto'\n[tutorial]\nintro_instance_mode = 'isolated'\n\
            [world_rewrite]\nw0_validate_on_start = false\nw1_command_queue = 7\nw2_sector_cache = 9\nw2_world_directory = 'D:/w'\n");
        assert_eq!((config.worlds.command_queue, config.worlds.sector_cache, config.worlds.directory.as_str()), (7, 9, "D:/w"));
        config.validate().unwrap();
    }

    fn derived(toml_text: &str) -> FluxConfig {
        let mut config: FluxConfig = toml::from_str(toml_text).unwrap();
        config.derive_storage_paths();
        config
    }

    #[test]
    fn storage_paths_unchanged_with_default_storage_directory() {
        let config = derived(DEFAULT_FLUX_CONFIG);
        assert_eq!(config.filesystem.universe_directory, "storage/universe");
        assert_eq!(config.filesystem.player_directory, "storage/player");
        assert_eq!(config.worlds.directory, "storage/flux-worlds");
    }

    #[test]
    fn default_storage_paths_follow_custom_storage_directory() {
        // The alpha56 harness case: only storage_directory moved, the World
        // directory stayed at its default and used ./storage/flux-worlds.
        let config = derived("[filesystem]\nstorage_directory = 'C:/run/server/storage/'\n\
            universe_directory = 'storage\\universe'\n\
            [world_rewrite]\nw2_world_directory = 'storage/flux-worlds'\n");
        assert_eq!(config.filesystem.universe_directory, "C:/run/server/storage/universe");
        assert_eq!(config.filesystem.player_directory, "C:/run/server/storage/player");
        assert_eq!(config.worlds.directory, "C:/run/server/storage/flux-worlds");
        let empty = derived("[filesystem]\nstorage_directory = 'data'\n[world_rewrite]\nw2_world_directory = ''\n");
        assert_eq!(empty.worlds.directory, "data/flux-worlds");
    }

    #[test]
    fn explicit_storage_paths_are_kept() {
        let config = derived("[filesystem]\nstorage_directory = 'data'\nplayer_directory = 'players'\n\
            [world_rewrite]\nw2_world_directory = 'D:/worlds'\n");
        assert_eq!(config.filesystem.player_directory, "players");
        assert_eq!(config.worlds.directory, "D:/worlds");
        assert_eq!(config.filesystem.universe_directory, "data/universe");
    }
}
