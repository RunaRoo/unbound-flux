//! Live Lua compatibility report.
//!
//! `logs/lua-errors.txt` lists what went wrong in scripts since the start, each
//! problem once with its count; it exists only when there was something.
//! `LuaReport.json` / `LuaReport.txt` are intentionally overwritten atomically
//! as a `debug` build runs. They describe the VM/dialect actually in use, truthful
//! callback coverage, and aggregated Lua failures observed in gameplay/mod and
//! PluginAPI contexts.

use crate::{
    config::LuaConfig,
    gameplay_lua::ownership::rust_callback,
    scripting::{backend::LuaBackend, engine::LuaEngineDescriptor},
    starbound_lua::{
        api::ContextApiRegistry,
        dialect::{LuaApiContract, LuaApiDialect},
        host::{BOOTSTRAP_ROOT_CALLBACKS, IMPLEMENTED_ROOT_CALLBACKS},
        manifest::{VANILLA_CONTEXT_NAMESPACES, VANILLA_UTILITY_CALLBACKS},
    },
};
use chrono::Local;
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

static REPORT: OnceLock<Mutex<LuaReportState>> = OnceLock::new();

#[derive(Debug, Clone, Serialize)]
pub struct LuaNamespaceCoverage {
    pub implemented: usize,
    pub audited: usize,
    pub implemented_callbacks: Vec<String>,
    pub missing_callbacks: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LuaRuntimeInfo {
    pub configured_backend: String,
    pub asset_digest: String,
    pub selected_backend: String,
    pub engine: String,
    pub language: String,
    pub pure_rust: bool,
    pub jit: bool,
    pub configured_dialect: String,
    pub resolved_dialect: String,
    pub dialect_source_version: String,
    pub base_starbound_version: String,
    pub audited_callback_registrations: usize,
    pub exact_vm_semantics: bool,
    pub active_item_adapter_available: bool,
    pub base_environment_adapter_available: bool,
    pub shared_module_source_cache: bool,
    pub bootstrap_root_callbacks: usize,
    pub gameplay_root_callbacks: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct LuaErrorEntry {
    pub category: String,
    pub context: String,
    pub asset: String,
    pub message: String,
    pub count: u64,
    pub first_seen: String,
    pub last_seen: String,
}

#[derive(Debug, Clone, Serialize)]
struct LuaReportDocument {
    title: &'static str,
    flux_version: &'static str,
    generated_at: String,
    error_policy: String,
    runtime: Option<LuaRuntimeInfo>,
    namespaces: BTreeMap<String, LuaNamespaceCoverage>,
    errors: Vec<LuaErrorEntry>,
    suppressed_distinct_errors: u64,
}

struct LuaReportState {
    errors_path: PathBuf,
    directory: PathBuf,
    policy: String,
    runtime: Option<LuaRuntimeInfo>,
    namespaces: BTreeMap<String, LuaNamespaceCoverage>,
    errors: BTreeMap<String, LuaErrorEntry>,
    dirty: bool,
    suppressed_distinct_errors: u64,
}

pub fn initialize(logs: &str, directory: &str, policy: &str) {
    let directory = PathBuf::from(directory);
    let errors_path = Path::new(logs).join("lua-errors.txt");
    let _ = fs::rename(&errors_path, errors_path.with_file_name("lua-errors-last-run.txt"));
    let state = LuaReportState {
        errors_path,
        directory,
        policy: policy.to_owned(),
        runtime: None,
        namespaces: BTreeMap::new(),
        errors: BTreeMap::new(), dirty: false, suppressed_distinct_errors: 0,
    };
    let lock = REPORT.get_or_init(|| Mutex::new(state));
    if let Ok(mut report) = lock.lock() {
        report.policy = policy.to_owned();
        report.runtime = None;
        report.namespaces.clear();
        report.errors.clear(); report.dirty = false; report.suppressed_distinct_errors = 0;
        let _ = write_report(&report);
    }
}

pub fn record_runtime(
    config: &LuaConfig,
    backend: LuaBackend,
    descriptor: LuaEngineDescriptor,
    contract: LuaApiContract,
    asset_digest: &str,
) {
    let Some(lock) = REPORT.get() else { return; };
    let Ok(mut report) = lock.lock() else { return; };

    report.runtime = Some(LuaRuntimeInfo {
        configured_backend: config.backend.clone(),
        asset_digest: asset_digest.to_owned(),
        selected_backend: backend.name().to_owned(),
        engine: descriptor.implementation.to_owned(),
        language: descriptor.language.to_owned(),
        pure_rust: descriptor.pure_rust,
        jit: descriptor.jit,
        configured_dialect: config.dialect.clone(),
        resolved_dialect: contract.dialect_name().to_owned(),
        dialect_source_version: contract.capabilities().implementation_version.to_owned(),
        base_starbound_version: contract.capabilities().starbound_version.to_owned(),
        audited_callback_registrations: contract.capabilities().callback_registrations,
        exact_vm_semantics: exact_vm_semantics(contract, backend),
        active_item_adapter_available: crate::item::active_item_backend_supported(backend),
        base_environment_adapter_available: matches!(backend, LuaBackend::NativeBridge | LuaBackend::RustLua | LuaBackend::PucLua),
        shared_module_source_cache: matches!(backend, LuaBackend::RustLua | LuaBackend::PucLua),
        bootstrap_root_callbacks: BOOTSTRAP_ROOT_CALLBACKS.len(),
        gameplay_root_callbacks: IMPLEMENTED_ROOT_CALLBACKS.len(),
    });
    report.namespaces = namespace_coverage(contract);
    let _ = write_report(&report);
}


fn exact_vm_semantics(contract: LuaApiContract, backend: LuaBackend) -> bool {
    match backend {
        // The optional native bridge is the audited Vanilla VM itself.
        LuaBackend::NativeBridge => contract.resolved == LuaApiDialect::Vanilla,
        // Vanilla and OpenStarbound both use the Lua 5.3 family. PUC Lua is
        // an optional language-compatible backend; gameplay parity is gated by
        // stock Starbound assets/regressions rather than differential testing.
        LuaBackend::PucLua => matches!(
            contract.resolved,
            LuaApiDialect::Vanilla | LuaApiDialect::OpenStarbound
        ),
        // xStarbound's explicit-null truthiness and language extensions are
        // VM-level Pluto behavior.
        LuaBackend::Pluto => contract.resolved == LuaApiDialect::XStarbound,
        // RustLua and Luau are compatibility backends. They may pass the
        // selected dialect's qualification suite, but we do not claim exact
        // VM identity merely because shims exist.
        LuaBackend::RustLua | LuaBackend::SuperfastLua => false,
    }
}

/// Record one Lua-related failure. Identical failures are aggregated so a bad
/// mod cannot turn LuaReport into another multi-megabyte server log.
pub fn record_gameplay_error(context: &str, asset: &str, message: &str) {
    record_error_impl("gameplay", context, asset, message, false);
}
pub fn flush_pending() {
    let Some(lock) = REPORT.get() else { return; };
    let Ok(mut report) = lock.lock() else { return; };
    if report.dirty && write_report(&report).is_ok() { report.dirty = false; }
}
/// Error counts keyed by (asset, message), for the debug selftest diff.
pub fn error_counts() -> BTreeMap<(String, String), u64> {
    let Some(lock) = REPORT.get() else { return BTreeMap::new() };
    let Ok(report) = lock.lock() else { return BTreeMap::new() };
    let mut out = BTreeMap::new();
    for entry in report.errors.values() {
        *out.entry((entry.asset.clone(), entry.message.clone())).or_insert(0) += entry.count;
    }
    out
}
pub fn record_error(category: &str, context: &str, asset: &str, message: &str) {
    record_error_impl(category, context, asset, message, true);
}
/// Like `record_error`, but written on the next periodic flush. Use this from
/// simulation ticks so a repeating failure never causes per-tick disk writes.
pub fn record_deferred(category: &str, context: &str, asset: &str, message: &str) {
    record_error_impl(category, context, asset, message, false);
}
fn record_error_impl(category: &str, context: &str, asset: &str, message: &str, immediate: bool) {
    let Some(lock) = REPORT.get() else { return; };
    let Ok(mut report) = lock.lock() else { return; };
    let now = Local::now().to_rfc3339();
    let message = normalize_message(message);
    let key = format!("{category}\u{1f}{context}\u{1f}{asset}\u{1f}{message}");
    match report.errors.get_mut(&key) {
        Some(entry) => {
            entry.count = entry.count.saturating_add(1);
            entry.last_seen = now;
        }
        None => {
            if report.errors.len() >= 512 {
                report.suppressed_distinct_errors = report.suppressed_distinct_errors.saturating_add(1);
                report.dirty = true;
                return;
            }
            // A caller that defers leaves the telling to the report. Without
            // report files, say it once in the log.
            if !immediate && !cfg!(feature = "debug") {
                tracing::warn!(category, context, asset, error = %message, "content problem (told once)");
            }
            report.errors.insert(key, LuaErrorEntry {
                category: category.to_owned(),
                context: context.to_owned(),
                asset: asset.to_owned(),
                message,
                count: 1,
                first_seen: now.clone(),
                last_seen: now,
            });
        }
    }
    report.dirty = true;
    if immediate && write_report(&report).is_ok() { report.dirty = false; }
}

pub fn classify_error(message: &str) -> &'static str {
    let lower = message.to_ascii_lowercase();
    if lower.contains("attempt to index a nil value (global") {
        "MissingNamespace"
    } else if lower.contains("attempt to call a nil value (field")
        || lower.contains("callback") && lower.contains("not implemented")
    {
        "MissingCallback"
    } else if lower.contains("missing service") || lower.contains("currently admitted lua capability") {
        "MissingHostService"
    } else if lower.contains("dialect") && (lower.contains("unavailable") || lower.contains("unsupported")) {
        "DialectMismatch"
    } else if lower.contains("json") && (lower.contains("convert") || lower.contains("must be") || lower.contains("decode")) {
        "JsonConversionError"
    } else if lower.contains("integer") || lower.contains("numeric") {
        "TypeConversionError"
    } else if lower.contains("require") && (lower.contains("asset") || lower.contains("module")) {
        "AssetRequireError"
    } else if lower.contains("syntax") || lower.contains("parse error") {
        "LuaSyntaxError"
    } else if lower.contains("instruction budget") || lower.contains("timeout") {
        "InstructionBudgetExceeded"
    } else {
        "LuaRuntimeError"
    }
}

/// Compatibility hook used only by the optional legacy/native bridge.
pub fn record_native(level: u8, message: &str) {
    if level < 2 { return; }
    let lower = message.to_ascii_lowercase();
    if !["asset", "patch", "recipe", "object", "script", "mod", "lua"]
        .iter()
        .any(|term| lower.contains(term))
    {
        return;
    }
    record_error(
        if level >= 3 { "NativeCompatibilityError" } else { "NativeCompatibilityWarning" },
        "NativeBridge",
        "",
        message,
    );
}

/// Kept as a small migration wrapper for older call sites.
pub fn record_lua_contract(contract: LuaApiContract) {
    let Some(lock) = REPORT.get() else { return; };
    let Ok(mut report) = lock.lock() else { return; };
    report.namespaces = namespace_coverage(contract);
    let _ = write_report(&report);
}

fn namespace_coverage(contract: LuaApiContract) -> BTreeMap<String, LuaNamespaceCoverage> {
    let mut implemented = BTreeMap::<String, BTreeSet<String>>::new();
    implemented.insert(
        "root".into(),
        IMPLEMENTED_ROOT_CALLBACKS.iter().map(|name| (*name).to_owned()).collect(),
    );
    implemented.insert(
        "sb".into(),
        VANILLA_UTILITY_CALLBACKS.iter().map(|name| (*name).to_owned()).collect(),
    );
    for function in ContextApiRegistry::standard().functions() {
        if contract.is_audited_namespace(function.namespace)
            && contract.supports_callback(function.namespace, function.name)
        {
            implemented
                .entry(function.namespace.to_owned())
                .or_default()
                .insert(function.name.to_owned());
        }
    }

    for namespace in VANILLA_CONTEXT_NAMESPACES {
        for name in contract.callback_names(namespace) {
            if rust_callback(namespace, name) {
                implemented.entry((*namespace).to_owned()).or_default().insert(name.to_owned());
            }
        }
    }

    let mut namespaces = Vec::from(VANILLA_CONTEXT_NAMESPACES);
    namespaces.extend(["root", "sb"]);
    namespaces.sort_unstable();
    namespaces.dedup();
    namespaces.into_iter().filter_map(|namespace| {
        let audited_names = contract.callback_names(namespace).collect::<Vec<_>>();
        if audited_names.is_empty() {
            return None;
        }
        let available = implemented.get(namespace);
        let implemented_callbacks = audited_names
            .iter()
            .copied()
            .filter(|name| available.is_some_and(|set| set.contains(*name)))
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let missing_callbacks = audited_names
            .iter()
            .copied()
            .filter(|name| !available.is_some_and(|set| set.contains(*name)))
            .map(str::to_owned)
            .collect::<Vec<_>>();
        Some((
            namespace.to_owned(),
            LuaNamespaceCoverage {
                implemented: implemented_callbacks.len(),
                audited: audited_names.len(),
                implemented_callbacks,
                missing_callbacks,
            },
        ))
    }).collect()
}

fn normalize_message(message: &str) -> String {
    const MAX: usize = 8 * 1024;
    let trimmed = message.trim();
    if trimmed.len() <= MAX {
        return trimmed.to_owned();
    }
    let mut end = MAX;
    while !trimmed.is_char_boundary(end) { end -= 1; }
    format!("{}\n... <truncated>", &trimmed[..end])
}

fn document(state: &LuaReportState) -> LuaReportDocument {
    LuaReportDocument {
        title: "Unbound: Flux LuaReport",
        flux_version: crate::version::VERSION,
        generated_at: Local::now().to_rfc3339(),
        error_policy: state.policy.clone(),
        runtime: state.runtime.clone(),
        namespaces: state.namespaces.clone(),
        errors: state.errors.values().cloned().collect(),
        suppressed_distinct_errors: state.suppressed_distinct_errors,
    }
}

fn write_report(state: &LuaReportState) -> std::io::Result<()> {
    if !state.errors.is_empty() {
        if let Some(logs) = state.errors_path.parent() { fs::create_dir_all(logs)?; }
        atomic_write(&state.errors_path, format!("{}\nLua errors since the start, last written {}\n\n{}",
            crate::version::describe(), Local::now().to_rfc3339(), error_list(state)).as_bytes())?;
    }
    if !cfg!(feature = "debug") { return Ok(()); }
    fs::create_dir_all(&state.directory)?;
    let doc = document(state);
    let json = serde_json::to_vec_pretty(&doc)
        .map_err(std::io::Error::other)?;
    atomic_write(&state.directory.join("LuaReport.json"), &json)?;

    let mut text = String::new();
    text.push_str("Unbound: Flux LuaReport\n");
    text.push_str(&format!("Flux: {}\n", doc.flux_version));
    text.push_str(&format!("Generated: {}\n", doc.generated_at));
    text.push_str(&format!("Error policy: {}\n", doc.error_policy));
    if let Some(runtime) = &doc.runtime {
        text.push_str(&format!("VM: {} ({})\n", runtime.selected_backend, runtime.engine));
        text.push_str(&format!("Asset digest: {}\n", runtime.asset_digest));
        text.push_str(&format!("Language: {}\n", runtime.language));
        text.push_str(&format!("Dialect: {} (source {}, Starbound {})\n",
            runtime.resolved_dialect, runtime.dialect_source_version, runtime.base_starbound_version));
        text.push_str(&format!("Configured: backend={} dialect={}\n",
            runtime.configured_backend, runtime.configured_dialect));
        text.push_str(&format!("Audited callbacks: {}\n", runtime.audited_callback_registrations));
        text.push_str(&format!("Exact VM semantics: {}\n", runtime.exact_vm_semantics));
        text.push_str(&format!("ActiveItem adapter admitted: {}\n", runtime.active_item_adapter_available));
        text.push_str(&format!("Base environment adapter: {}\n", runtime.base_environment_adapter_available));
        text.push_str(&format!("Shared module source cache: {}\n", runtime.shared_module_source_cache));
        text.push_str(&format!("Root callbacks: bootstrap={} gameplay={}\n",
            runtime.bootstrap_root_callbacks, runtime.gameplay_root_callbacks));
    } else {
        text.push_str("VM: not initialized yet\n");
    }
    text.push_str("\nNamespace coverage:\n");
    for (namespace, coverage) in &doc.namespaces {
        text.push_str(&format!("  {namespace}: {}/{}\n", coverage.implemented, coverage.audited));
        if !coverage.missing_callbacks.is_empty() {
            text.push_str(&format!("    missing: {}\n", coverage.missing_callbacks.join(", ")));
        }
    }
    text.push_str("\nErrors:\n");
    text.push_str(&error_list(state));
    atomic_write(&state.directory.join("LuaReport.txt"), text.as_bytes())
}

fn error_list(state: &LuaReportState) -> String {
    let mut text = String::new();
    for error in state.errors.values() {
        text.push_str(&format!(
            "  [{}] x{} context={} asset={}\n    first={} last={}\n    {}\n",
            error.category,
            error.count,
            error.context,
            if error.asset.is_empty() { "-" } else { &error.asset },
            error.first_seen,
            error.last_seen,
            error.message.replace('\n', "\n    "),
        ));
    }
    if text.is_empty() { text.push_str("  none\n"); }
    if state.suppressed_distinct_errors > 0 {
        text.push_str(&format!("  and {} other problems (only 512 are listed)\n", state.suppressed_distinct_errors));
    }
    text
}

fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temporary = path.with_extension(format!("{}.tmp", path.extension().and_then(|v| v.to_str()).unwrap_or("report")));
    fs::write(&temporary, bytes)?;
    match fs::rename(&temporary, path) {
        Ok(()) => Ok(()),
        Err(error) => {
            // Windows cannot atomically replace an existing destination with
            // rename. Keep a portable fallback for server hosts that move the
            // same universe between platforms.
            if path.exists() {
                fs::remove_file(path)?;
                fs::rename(temporary, path)
            } else {
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_classifier_catches_missing_namespace_and_callback() {
        assert_eq!(
            classify_error("attempt to index a nil value (global 'animator')"),
            "MissingNamespace"
        );
        assert_eq!(
            classify_error("attempt to call a nil value (field 'imageSize')"),
            "MissingCallback"
        );
    }

    #[test]
    fn vanilla_root_report_has_no_gaps() {
        let contract = LuaApiContract::resolve(LuaApiDialect::Vanilla);
        let coverage = namespace_coverage(contract);
        let root = coverage.get("root").unwrap();
        assert_eq!(root.implemented, 50);
        assert_eq!(root.audited, 50);
        assert!(root.implemented_callbacks.iter().any(|name| name == "createTreasure"));
        assert!(root.implemented_callbacks.iter().any(|name| name == "monsterSkillParameter"));
        assert!(root.implemented_callbacks.iter().any(|name| name == "elementalResistance"));
        assert!(root.implemented_callbacks.iter().any(|name| name == "projectileConfig"));
        assert!(root.implemented_callbacks.iter().any(|name| name == "npcVariant"));
        assert!(root.missing_callbacks.is_empty());
    }
}
