use serde::{Deserialize, Serialize};
use std::str::FromStr;

use crate::starbound_lua::dialect_manifest::{
    CALLBACKS, NAMESPACE_COUNTS, OPENSTARBOUND_CALLBACK_REGISTRATIONS,
    OPENSTARBOUND_MASK, VANILLA_CALLBACK_REGISTRATIONS, VANILLA_MASK,
    XSTARBOUND_CALLBACK_REGISTRATIONS, XSTARBOUND_MASK,
};

/// Starbound gameplay/content Lua API family.
///
/// A dialect describes the *game-visible contract*, never the VM implementation.
/// `rustlua`, PUC-Rio Lua, Luau, and Pluto are execution backends/languages and
/// may be paired with a dialect when their semantics are compatible enough.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LuaApiDialect {
    Auto,
    Vanilla,
    OpenStarbound,
    XStarbound,
}

impl Default for LuaApiDialect {
    fn default() -> Self {
        Self::Auto
    }
}

impl FromStr for LuaApiDialect {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "vanilla" => Ok(Self::Vanilla),
            "openstarbound" | "open_starbound" | "opensb" | "osb" => {
                Ok(Self::OpenStarbound)
            }
            "xstarbound" | "x_starbound" | "xsb" => Ok(Self::XStarbound),
            // Migration aliases from pre-0.36 Flux configuration. There is no
            // separate Flux gameplay dialect; stock content begins at Vanilla.
            "strict" | "native" | "flux" => Ok(Self::Vanilla),
            other => Err(format!("unknown Starbound Lua API dialect '{other}'")),
        }
    }
}

/// Language semantics expected by assets written specifically for a dialect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LuaLanguageProfile {
    /// Stock Starbound 1.4.4 and OpenStarbound 0.1.14.1 embed Lua 5.3.
    Lua53,
    /// xStarbound 4.5.2.4 embeds a Lua 5.4 based Pluto runtime and accepts
    /// both `.lua` and `.pluto` content.
    Lua54Pluto,
}

impl LuaLanguageProfile {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Lua53 => "lua53",
            Self::Lua54Pluto => "lua54+pluto",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JsonNullModel {
    /// Stock/OpenSB model: JSON null is represented through Starbound's
    /// Lua<->JSON compatibility bookkeeping and callback-facing nil behavior.
    VanillaTaggedNil,
    /// xStarbound adds explicit `null` / `json.null` values which are distinct
    /// from nil on input while retaining compatibility-oriented callback output.
    XStarboundExplicitNull,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CallbackOrigin {
    Vanilla,
    OpenStarbound,
    XStarbound,
    /// Added independently/shared by both audited forks, but not by Vanilla.
    SharedForkExtension,
}

/// Script-bearing asset form understood by a Starbound API dialect. This is
/// intentionally separate from the VM backend: recognizing a `.pluto` asset
/// does not imply the selected VM can execute Pluto syntax.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScriptAssetKind {
    Lua,
    Pluto,
    LuaAssetPatch,
    PlutoAssetPatch,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DialectNamespaceDelta {
    pub namespace: &'static str,
    /// Vanilla callbacks retained by this dialect.
    pub inherited: usize,
    /// Callbacks added by this dialect compared with Vanilla.
    pub added: usize,
    /// Vanilla callbacks absent from this dialect.
    pub removed: usize,
    pub total: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LuaDialectCapabilities {
    pub dialect: LuaApiDialect,
    /// Fork/source version audited into this Flux build.
    pub implementation_version: &'static str,
    pub starbound_version: &'static str,
    pub language: LuaLanguageProfile,
    pub json_null_model: JsonNullModel,
    pub callback_registrations: usize,
    pub supports_lua_asset_patches: bool,
    pub supports_asset_preprocessors: bool,
    pub supports_pluto_scripts: bool,
    pub supports_pluto_asset_patches: bool,
    pub supports_pluto_versioning_scripts: bool,
    /// Exact execution of this dialect requires the Pluto VM itself rather than
    /// merely accepting Pluto-suffixed assets. xStarbound relies on VM-level
    /// semantics (notably its falsy explicit-null sentinel) even for `.lua`.
    pub requires_pluto_vm_for_exact_semantics: bool,
    /// xStarbound can safely isolate contexts instead of relying on legacy
    /// shared-state/smuggling behavior. Flux always prefers isolation.
    pub supports_isolated_script_states: bool,
}

pub const VANILLA_CAPABILITIES: LuaDialectCapabilities = LuaDialectCapabilities {
    dialect: LuaApiDialect::Vanilla,
    implementation_version: "1.4.4",
    starbound_version: "1.4.4",
    language: LuaLanguageProfile::Lua53,
    json_null_model: JsonNullModel::VanillaTaggedNil,
    callback_registrations: VANILLA_CALLBACK_REGISTRATIONS,
    supports_lua_asset_patches: false,
    supports_asset_preprocessors: false,
    supports_pluto_scripts: false,
    supports_pluto_asset_patches: false,
    supports_pluto_versioning_scripts: false,
    requires_pluto_vm_for_exact_semantics: false,
    supports_isolated_script_states: true,
};

pub const OPENSTARBOUND_CAPABILITIES: LuaDialectCapabilities = LuaDialectCapabilities {
    dialect: LuaApiDialect::OpenStarbound,
    implementation_version: "0.1.14.1",
    starbound_version: "1.4.4",
    language: LuaLanguageProfile::Lua53,
    json_null_model: JsonNullModel::VanillaTaggedNil,
    callback_registrations: OPENSTARBOUND_CALLBACK_REGISTRATIONS,
    supports_lua_asset_patches: true,
    supports_asset_preprocessors: true,
    supports_pluto_scripts: false,
    supports_pluto_asset_patches: false,
    supports_pluto_versioning_scripts: false,
    requires_pluto_vm_for_exact_semantics: false,
    supports_isolated_script_states: true,
};

pub const XSTARBOUND_CAPABILITIES: LuaDialectCapabilities = LuaDialectCapabilities {
    dialect: LuaApiDialect::XStarbound,
    implementation_version: "4.5.2.4",
    starbound_version: "1.4.4",
    language: LuaLanguageProfile::Lua54Pluto,
    json_null_model: JsonNullModel::XStarboundExplicitNull,
    callback_registrations: XSTARBOUND_CALLBACK_REGISTRATIONS,
    supports_lua_asset_patches: true,
    supports_asset_preprocessors: true,
    supports_pluto_scripts: true,
    supports_pluto_asset_patches: true,
    supports_pluto_versioning_scripts: true,
    requires_pluto_vm_for_exact_semantics: true,
    supports_isolated_script_states: true,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LuaDialectIssue {
    MissingCallback {
        namespace: String,
        name: String,
        available_in: Vec<LuaApiDialect>,
    },
    UnsupportedScriptAsset {
        path: String,
        kind: ScriptAssetKind,
        available_in: Vec<LuaApiDialect>,
    },
}

/// Result of checking a concrete mod/content requirement set against one
/// Starbound API dialect.  This is deliberately backend-agnostic: a compatible
/// xStarbound contract can still require a Pluto-capable VM for `.pluto` files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LuaDialectAssessment {
    pub dialect: LuaApiDialect,
    pub issues: Vec<LuaDialectIssue>,
    pub requires_pluto_vm: bool,
}

impl LuaDialectAssessment {
    pub fn is_compatible(&self) -> bool {
        self.issues.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LuaCallbackRequirement<'a> {
    pub namespace: &'a str,
    pub name: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LuaApiContract {
    pub requested: LuaApiDialect,
    pub resolved: LuaApiDialect,
}

impl LuaApiContract {
    pub fn from_lua_config(config: &crate::config::LuaConfig) -> Result<Self, String> {
        let requested = LuaApiDialect::from_str(&config.dialect)?;
        Ok(Self::resolve(requested))
    }

    /// `auto` intentionally remains Vanilla until asset-level dialect detection
    /// is proven. Silently promoting a normal mod pack to a fork API can mask
    /// compatibility bugs just as badly as missing callbacks can.
    pub const fn resolve(requested: LuaApiDialect) -> Self {
        let resolved = match requested {
            LuaApiDialect::Auto => LuaApiDialect::Vanilla,
            dialect => dialect,
        };
        Self { requested, resolved }
    }

    pub const fn dialect_name(self) -> &'static str {
        dialect_name(self.resolved)
    }

    /// Compatibility alias for older 0.36-r1 call sites.
    pub const fn profile_name(self) -> &'static str {
        self.dialect_name()
    }

    pub const fn is_fork_dialect(self) -> bool {
        matches!(self.resolved, LuaApiDialect::OpenStarbound | LuaApiDialect::XStarbound)
    }

    pub const fn capabilities(self) -> &'static LuaDialectCapabilities {
        match self.resolved {
            LuaApiDialect::Auto | LuaApiDialect::Vanilla => &VANILLA_CAPABILITIES,
            LuaApiDialect::OpenStarbound => &OPENSTARBOUND_CAPABILITIES,
            LuaApiDialect::XStarbound => &XSTARBOUND_CAPABILITIES,
        }
    }

    /// Whether exact parity depends on Pluto VM behavior rather than only the
    /// callback/script-asset surface. Backend selection consumes this
    /// capability instead of hard-coding the xStarbound enum.
    pub const fn requires_pluto_vm_for_exact_semantics(self) -> bool {
        self.capabilities().requires_pluto_vm_for_exact_semantics
    }

    pub const fn language(self) -> LuaLanguageProfile {
        self.capabilities().language
    }

    /// True when the audited source for this dialect registers the callback in
    /// the given public namespace/context surface.
    pub fn supports_callback(self, namespace: &str, name: &str) -> bool {
        let mask = dialect_mask(self.resolved);
        CALLBACKS.iter().any(|entry| {
            entry.namespace == namespace && entry.name == name && entry.dialect_mask & mask != 0
        })
    }

    /// Returns the first audited API family responsible for a callback.
    pub fn callback_origin(self, namespace: &str, name: &str) -> Option<CallbackOrigin> {
        let entry = CALLBACKS
            .iter()
            .find(|entry| entry.namespace == namespace && entry.name == name)?;
        if entry.dialect_mask & dialect_mask(self.resolved) == 0 {
            return None;
        }
        if entry.dialect_mask & VANILLA_MASK != 0 {
            return Some(CallbackOrigin::Vanilla);
        }
        let open = entry.dialect_mask & OPENSTARBOUND_MASK != 0;
        let x = entry.dialect_mask & XSTARBOUND_MASK != 0;
        Some(match (open, x) {
            (true, true) => CallbackOrigin::SharedForkExtension,
            (true, false) => CallbackOrigin::OpenStarbound,
            (false, true) => CallbackOrigin::XStarbound,
            (false, false) => return None,
        })
    }

    /// Number of callback names registered in an audited namespace for this
    /// dialect. This is a source-audit number, not Flux implementation coverage.
    pub fn namespace_callback_count(self, namespace: &str) -> usize {
        let Some(entry) = NAMESPACE_COUNTS.iter().find(|entry| entry.namespace == namespace) else {
            return 0;
        };
        match self.resolved {
            LuaApiDialect::Auto | LuaApiDialect::Vanilla => entry.vanilla,
            LuaApiDialect::OpenStarbound => entry.openstarbound,
            LuaApiDialect::XStarbound => entry.xstarbound,
        }
    }

    /// True when this namespace is part of the checked public callback
    /// inventory. Namespaces outside this table (for example Flux-internal
    /// lifecycle helpers) are deliberately not filtered by dialect.
    pub fn is_audited_namespace(self, namespace: &str) -> bool {
        NAMESPACE_COUNTS.iter().any(|entry| entry.namespace == namespace)
    }

    /// Source-level delta against stock Starbound for one namespace. This is
    /// useful for compatibility reports and keeps fork conditionals out of
    /// gameplay modules.
    pub fn namespace_delta(self, namespace: &str) -> Option<DialectNamespaceDelta> {
        let counts = NAMESPACE_COUNTS.iter().find(|entry| entry.namespace == namespace)?;
        let selected_mask = dialect_mask(self.resolved);
        let inherited = CALLBACKS
            .iter()
            .filter(|entry| {
                entry.namespace == namespace
                    && entry.dialect_mask & VANILLA_MASK != 0
                    && entry.dialect_mask & selected_mask != 0
            })
            .count();
        let added = CALLBACKS
            .iter()
            .filter(|entry| {
                entry.namespace == namespace
                    && entry.dialect_mask & VANILLA_MASK == 0
                    && entry.dialect_mask & selected_mask != 0
            })
            .count();
        let removed = counts.vanilla.saturating_sub(inherited);
        Some(DialectNamespaceDelta {
            namespace: counts.namespace,
            inherited,
            added,
            removed,
            total: inherited + added,
        })
    }

    /// Vanilla callbacks which are *not* present in the selected fork. Forks
    /// are not assumed to be strict supersets of Vanilla.
    pub fn removed_vanilla_callbacks(self, namespace: &str) -> impl Iterator<Item = &'static str> {
        let mask = dialect_mask(self.resolved);
        CALLBACKS.iter().filter_map(move |entry| {
            (entry.namespace == namespace
                && entry.dialect_mask & VANILLA_MASK != 0
                && entry.dialect_mask & mask == 0)
                .then_some(entry.name)
        })
    }

    pub fn callback_names(self, namespace: &str) -> impl Iterator<Item = &'static str> {
        let mask = dialect_mask(self.resolved);
        CALLBACKS.iter().filter_map(move |entry| {
            (entry.namespace == namespace && entry.dialect_mask & mask != 0).then_some(entry.name)
        })
    }

    pub fn extension_callbacks(self, namespace: &str) -> impl Iterator<Item = &'static str> {
        let mask = dialect_mask(self.resolved);
        CALLBACKS.iter().filter_map(move |entry| {
            (entry.namespace == namespace
                && entry.dialect_mask & mask != 0
                && entry.dialect_mask & VANILLA_MASK == 0)
                .then_some(entry.name)
        })
    }

    /// Classify script-bearing assets using the *dialect* rules. Ordinary JSON
    /// `.patch` assets are intentionally not classified here.
    pub fn classify_script_asset(self, path: &str) -> ScriptAssetKind {
        let lower = path.to_ascii_lowercase();
        if lower.ends_with(".patch.pluto") {
            return if self.capabilities().supports_pluto_asset_patches {
                ScriptAssetKind::PlutoAssetPatch
            } else {
                ScriptAssetKind::Other
            };
        }
        if lower.ends_with(".patch.lua") {
            return if self.capabilities().supports_lua_asset_patches {
                ScriptAssetKind::LuaAssetPatch
            } else {
                ScriptAssetKind::Other
            };
        }
        if lower.ends_with(".pluto") {
            return if self.capabilities().supports_pluto_scripts {
                ScriptAssetKind::Pluto
            } else {
                ScriptAssetKind::Other
            };
        }
        if lower.ends_with(".lua") {
            return ScriptAssetKind::Lua;
        }
        ScriptAssetKind::Other
    }

    /// Script source extensions accepted by the selected dialect.
    pub const fn script_extensions(self) -> &'static [&'static str] {
        match self.resolved {
            LuaApiDialect::XStarbound => &["lua", "pluto"],
            LuaApiDialect::Auto | LuaApiDialect::Vanilla | LuaApiDialect::OpenStarbound => &["lua"],
        }
    }

    /// Asset patch source suffixes, excluding ordinary JSON `.patch` files.
    pub const fn script_patch_suffixes(self) -> &'static [&'static str] {
        match self.resolved {
            LuaApiDialect::OpenStarbound => &[".patch.lua"],
            LuaApiDialect::XStarbound => &[".patch.lua", ".patch.pluto"],
            LuaApiDialect::Auto | LuaApiDialect::Vanilla => &[],
        }
    }

    pub fn accepts_script_path(self, path: &str) -> bool {
        let extension = path.rsplit_once('.').map(|(_, extension)| extension).unwrap_or("");
        self.script_extensions()
            .iter()
            .any(|candidate| extension.eq_ignore_ascii_case(candidate))
    }

    pub fn requires_pluto(self, path: &str) -> bool {
        matches!(
            self.classify_script_asset(path),
            ScriptAssetKind::Pluto | ScriptAssetKind::PlutoAssetPatch
        )
    }

    /// Return every audited dialect which exposes a callback.  Compatibility
    /// diagnostics use this to say *which* API a mod actually requires.
    pub fn supporting_dialects(namespace: &str, name: &str) -> Vec<LuaApiDialect> {
        let Some(entry) = CALLBACKS
            .iter()
            .find(|entry| entry.namespace == namespace && entry.name == name)
        else {
            return Vec::new();
        };
        let mut dialects = Vec::with_capacity(3);
        if entry.dialect_mask & VANILLA_MASK != 0 {
            dialects.push(LuaApiDialect::Vanilla);
        }
        if entry.dialect_mask & OPENSTARBOUND_MASK != 0 {
            dialects.push(LuaApiDialect::OpenStarbound);
        }
        if entry.dialect_mask & XSTARBOUND_MASK != 0 {
            dialects.push(LuaApiDialect::XStarbound);
        }
        dialects
    }

    /// Check callbacks and script-bearing assets as one mod/content requirement
    /// set.  The caller can feed this from an asset scanner, compatibility
    /// report, or test fixture without embedding fork conditionals elsewhere.
    pub fn assess_requirements<'a>(
        self,
        callbacks: impl IntoIterator<Item = LuaCallbackRequirement<'a>>,
        script_paths: impl IntoIterator<Item = &'a str>,
    ) -> LuaDialectAssessment {
        let mut issues = Vec::new();
        let mut requires_pluto_vm = false;

        for callback in callbacks {
            if !self.supports_callback(callback.namespace, callback.name) {
                issues.push(LuaDialectIssue::MissingCallback {
                    namespace: callback.namespace.to_owned(),
                    name: callback.name.to_owned(),
                    available_in: Self::supporting_dialects(callback.namespace, callback.name),
                });
            }
        }

        for path in script_paths {
            let kind = classify_script_asset_any_dialect(path);
            if matches!(kind, ScriptAssetKind::Pluto | ScriptAssetKind::PlutoAssetPatch) {
                requires_pluto_vm = true;
            }
            if kind != ScriptAssetKind::Other && self.classify_script_asset(path) == ScriptAssetKind::Other {
                issues.push(LuaDialectIssue::UnsupportedScriptAsset {
                    path: path.to_owned(),
                    kind,
                    available_in: supporting_dialects_for_script_kind(kind),
                });
            }
        }

        LuaDialectAssessment {
            dialect: self.resolved,
            issues,
            requires_pluto_vm,
        }
    }

    /// Pick the narrowest audited dialect capable of satisfying a requirement
    /// set.  Returns `None` when the requirements combine mutually exclusive
    /// fork-only APIs or contain an unknown callback/script form.
    pub fn narrowest_compatible_dialect<'a>(
        callbacks: &[LuaCallbackRequirement<'a>],
        script_paths: &[&'a str],
    ) -> Option<LuaApiDialect> {
        [
            LuaApiDialect::Vanilla,
            LuaApiDialect::OpenStarbound,
            LuaApiDialect::XStarbound,
        ]
        .into_iter()
        .find(|dialect| {
            LuaApiContract::resolve(*dialect)
                .assess_requirements(callbacks.iter().copied(), script_paths.iter().copied())
                .is_compatible()
        })
    }

    /// xStarbound prefers a Pluto versioning script when both `.pluto` and
    /// `.lua` exist for the same version jump. Other dialects never do.
    pub const fn prefers_pluto_versioning(self) -> bool {
        matches!(self.resolved, LuaApiDialect::XStarbound)
    }
}

/// Classify a script-bearing path without first choosing a dialect.
pub fn classify_script_asset_any_dialect(path: &str) -> ScriptAssetKind {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".patch.pluto") {
        ScriptAssetKind::PlutoAssetPatch
    } else if lower.ends_with(".patch.lua") {
        ScriptAssetKind::LuaAssetPatch
    } else if lower.ends_with(".pluto") {
        ScriptAssetKind::Pluto
    } else if lower.ends_with(".lua") {
        ScriptAssetKind::Lua
    } else {
        ScriptAssetKind::Other
    }
}

pub fn supporting_dialects_for_script_kind(kind: ScriptAssetKind) -> Vec<LuaApiDialect> {
    match kind {
        ScriptAssetKind::Lua => vec![
            LuaApiDialect::Vanilla,
            LuaApiDialect::OpenStarbound,
            LuaApiDialect::XStarbound,
        ],
        ScriptAssetKind::LuaAssetPatch => vec![
            LuaApiDialect::OpenStarbound,
            LuaApiDialect::XStarbound,
        ],
        ScriptAssetKind::Pluto | ScriptAssetKind::PlutoAssetPatch => {
            vec![LuaApiDialect::XStarbound]
        }
        ScriptAssetKind::Other => Vec::new(),
    }
}

pub const fn dialect_name(dialect: LuaApiDialect) -> &'static str {
    match dialect {
        LuaApiDialect::Auto => "auto",
        LuaApiDialect::Vanilla => "vanilla",
        LuaApiDialect::OpenStarbound => "openstarbound",
        LuaApiDialect::XStarbound => "xstarbound",
    }
}

pub const fn dialect_mask(dialect: LuaApiDialect) -> u8 {
    match dialect {
        LuaApiDialect::Auto | LuaApiDialect::Vanilla => VANILLA_MASK,
        LuaApiDialect::OpenStarbound => OPENSTARBOUND_MASK,
        LuaApiDialect::XStarbound => XSTARBOUND_MASK,
    }
}

/// Lowest audited dialect which can provide this callback. This is useful for
/// compatibility reports: a mod can be told *why* it cannot run under Vanilla
/// rather than receiving a generic missing-function error.
pub fn minimum_dialect_for_callback(namespace: &str, name: &str) -> Option<CallbackOrigin> {
    let entry = CALLBACKS
        .iter()
        .find(|entry| entry.namespace == namespace && entry.name == name)?;
    if entry.dialect_mask & VANILLA_MASK != 0 {
        return Some(CallbackOrigin::Vanilla);
    }
    let open = entry.dialect_mask & OPENSTARBOUND_MASK != 0;
    let x = entry.dialect_mask & XSTARBOUND_MASK != 0;
    Some(match (open, x) {
        (true, true) => CallbackOrigin::SharedForkExtension,
        (true, false) => CallbackOrigin::OpenStarbound,
        (false, true) => CallbackOrigin::XStarbound,
        (false, false) => return None,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn opensb_actor_movement_is_available() {
        let open = LuaApiContract::resolve(LuaApiDialect::OpenStarbound);
        for name in ["name", "setDuration", "setToolUsageSuppressed"] {
            assert!(open.supports_callback("effect", name));
            assert!(!open.supports_callback("status", name));
            assert!(!LuaApiContract::resolve(LuaApiDialect::Vanilla).supports_callback("effect", name));
        }
        assert!(open.supports_callback("effect", "addStatModifierGroup"));
        for name in ["baseParameters", "setAutoClearControls", "controlModifiers", "controlApproachVelocity", "controlPathMove"] {
            assert!(open.supports_callback("mcontroller", name), "{name}");
        }
    }

    use super::*;

    #[test]
    fn auto_remains_vanilla() {
        let contract = LuaApiContract::resolve(LuaApiDialect::Auto);
        assert_eq!(contract.resolved, LuaApiDialect::Vanilla);
    }

    #[test]
    fn audited_root_counts_match_sources() {
        assert_eq!(LuaApiContract::resolve(LuaApiDialect::Vanilla).namespace_callback_count("root"), 50);
        assert_eq!(LuaApiContract::resolve(LuaApiDialect::OpenStarbound).namespace_callback_count("root"), 76);
        assert_eq!(LuaApiContract::resolve(LuaApiDialect::XStarbound).namespace_callback_count("root"), 76);
    }

    #[test]
    fn fork_callbacks_are_not_exposed_to_vanilla() {
        let vanilla = LuaApiContract::resolve(LuaApiDialect::Vanilla);
        let open = LuaApiContract::resolve(LuaApiDialect::OpenStarbound);
        let x = LuaApiContract::resolve(LuaApiDialect::XStarbound);
        assert!(!vanilla.supports_callback("root", "assetsByExtension"));
        assert!(open.supports_callback("root", "assetsByExtension"));
        assert!(x.supports_callback("root", "assetsByExtension"));
        assert!(x.supports_callback("root", "assetPatchSources"));
        assert!(!open.supports_callback("root", "assetPatchSources"));
    }

    #[test]
    fn xstarbound_pluto_is_explicit() {
        let x = LuaApiContract::resolve(LuaApiDialect::XStarbound);
        let vanilla = LuaApiContract::resolve(LuaApiDialect::Vanilla);
        assert_eq!(x.language(), LuaLanguageProfile::Lua54Pluto);
        assert!(x.requires_pluto_vm_for_exact_semantics());
        assert!(!vanilla.requires_pluto_vm_for_exact_semantics());
        assert!(x.accepts_script_path("/scripts/test.pluto"));
        assert!(x.requires_pluto("/scripts/test.pluto"));
        assert!(x.prefers_pluto_versioning());
        assert_eq!(x.script_patch_suffixes(), &[".patch.lua", ".patch.pluto"]);
    }

    #[test]
    fn opensb_stays_lua53_but_supports_lua_asset_patches() {
        let open = LuaApiContract::resolve(LuaApiDialect::OpenStarbound);
        assert_eq!(open.language(), LuaLanguageProfile::Lua53);
        assert!(open.capabilities().supports_lua_asset_patches);
        assert!(!open.capabilities().supports_pluto_scripts);
        assert_eq!(open.script_patch_suffixes(), &[".patch.lua"]);
    }

    #[test]
    fn namespace_deltas_are_computed_from_the_audited_manifest() {
        let open = LuaApiContract::resolve(LuaApiDialect::OpenStarbound);
        let x = LuaApiContract::resolve(LuaApiDialect::XStarbound);
        let open_root = open.namespace_delta("root").unwrap();
        let x_world = x.namespace_delta("world").unwrap();
        assert_eq!(open_root.total, 76);
        assert_eq!(open_root.added + open_root.inherited, 76);
        assert_eq!(x_world.total, 220);
    }

    #[test]
    fn script_asset_classification_is_dialect_specific() {
        let vanilla = LuaApiContract::resolve(LuaApiDialect::Vanilla);
        let open = LuaApiContract::resolve(LuaApiDialect::OpenStarbound);
        let x = LuaApiContract::resolve(LuaApiDialect::XStarbound);
        assert_eq!(vanilla.classify_script_asset("/x.patch.lua"), ScriptAssetKind::Other);
        assert_eq!(open.classify_script_asset("/x.patch.lua"), ScriptAssetKind::LuaAssetPatch);
        assert_eq!(x.classify_script_asset("/x.patch.pluto"), ScriptAssetKind::PlutoAssetPatch);
        assert_eq!(x.classify_script_asset("/x.pluto"), ScriptAssetKind::Pluto);
    }

    #[test]
    fn legacy_profile_names_upgrade_to_vanilla() {
        assert_eq!(LuaApiDialect::from_str("strict").unwrap(), LuaApiDialect::Vanilla);
    }

    #[test]
    fn requirement_assessment_explains_the_needed_fork() {
        let callbacks = [LuaCallbackRequirement {
            namespace: "world",
            name: "weatherList",
        }];
        let vanilla = LuaApiContract::resolve(LuaApiDialect::Vanilla)
            .assess_requirements(callbacks, std::iter::empty());
        assert!(!vanilla.is_compatible());
        assert!(matches!(
            &vanilla.issues[0],
            LuaDialectIssue::MissingCallback { available_in, .. }
                if available_in == &vec![LuaApiDialect::XStarbound]
        ));
    }

    #[test]
    fn narrowest_dialect_accounts_for_script_patch_language() {
        let callbacks = [LuaCallbackRequirement {
            namespace: "root",
            name: "assetData",
        }];
        assert_eq!(
            LuaApiContract::narrowest_compatible_dialect(&callbacks, &["/items/example.patch.lua"]),
            Some(LuaApiDialect::OpenStarbound)
        );
        assert_eq!(
            LuaApiContract::narrowest_compatible_dialect(&callbacks, &["/scripts/example.pluto"]),
            Some(LuaApiDialect::XStarbound)
        );
    }

}
