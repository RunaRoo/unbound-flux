use std::collections::{BTreeMap, BTreeSet};

const INVENTORY: &str = include_str!("../../mod_api_inventory.txt");

#[derive(Debug, Clone)]
pub struct ApiCoverage {
    pub registrations: usize,
    pub unique_callbacks: usize,
    pub source_units: usize,
    /// Callbacks with a concrete Rust handler and typed host-service contract.
    pub rust_implemented: usize,
    /// Callbacks proven authoritative by stock-asset/gameplay semantic parity gates.
    pub rust_authoritative: usize,
    pub vanilla_authoritative: usize,
    pub namespaces: BTreeMap<String, usize>,
}

impl ApiCoverage {
    pub fn implemented_percent(&self) -> f64 {
        if self.unique_callbacks == 0 {
            0.0
        } else {
            self.rust_implemented as f64 * 100.0 / self.unique_callbacks as f64
        }
    }

    pub fn rust_percent(&self) -> f64 {
        if self.registrations == 0 {
            0.0
        } else {
            self.rust_authoritative as f64 * 100.0 / self.registrations as f64
        }
    }
}

pub fn coverage() -> ApiCoverage {
    let mut registrations = 0usize;
    let mut callbacks = BTreeSet::new();
    let mut sources = BTreeSet::new();
    let mut namespaces = BTreeMap::new();

    for line in INVENTORY.lines().skip(2) {
        let Some((callback, source)) = line.split_once('\t') else {
            continue;
        };
        if callback.is_empty() || source.is_empty() {
            continue;
        }
        registrations += 1;
        callbacks.insert(callback.to_owned());
        sources.insert(source.to_owned());
        *namespaces.entry(namespace_for(source).to_string()).or_insert(0) += 1;
    }

    let mut implemented_names = crate::starbound_lua::api::ContextApiRegistry::standard()
        .functions()
        .map(|function| function.name)
        .collect::<BTreeSet<_>>();
    implemented_names.extend(
        crate::starbound_lua::host::IMPLEMENTED_ROOT_CALLBACKS
            .iter()
            .copied(),
    );
    implemented_names.extend(crate::starbound_lua::manifest::VANILLA_UTILITY_CALLBACKS.iter().copied());
    let rust_implemented = callbacks
        .iter()
        .filter(|callback| implemented_names.contains(callback.as_str()))
        .count();

    // A callback moves to authoritative only after stock assets, regression
    // fixtures and gameplay/client behavior qualify arguments, return values,
    // errors, lifecycle and side effects against Vanilla semantics.
    // Implemented-but-unqualified handlers are visible separately and do not
    // inflate the migration percentage.
    let rust_authoritative = 0usize;

    ApiCoverage {
        registrations,
        unique_callbacks: callbacks.len(),
        source_units: sources.len(),
        rust_implemented,
        rust_authoritative,
        vanilla_authoritative: registrations.saturating_sub(rust_authoritative),
        namespaces,
    }
}

fn namespace_for(source: &str) -> &'static str {
    let name = source.rsplit('/').next().unwrap_or(source);
    if name.contains("WorldLua") { "world" }
    else if name.contains("PlayerLua") { "player" }
    else if name.contains("RootLua") { "root" }
    else if name.contains("EntityLua") { "entity" }
    else if name.contains("MovementController") { "mcontroller" }
    else if name.contains("AnimatorLua") { "animator" }
    else if name.contains("CelestialLua") { "celestial" }
    else if name.contains("UtilityLua") { "sb" }
    else if name.contains("ConfigLua") { "config" }
    else if name.contains("BehaviorLua") { "behavior" }
    else if name.contains("ActiveItem") { "activeItem" }
    else if name.contains("StatusController") { "status" }
    else if name.contains("Projectile") { "projectile" }
    else if name.contains("Monster") { "monster" }
    else if name.contains("Npc") { "npc" }
    else if name.contains("Object") { "object" }
    else if name.contains("Vehicle") { "vehicle" }
    else if name.contains("Stagehand") { "stagehand" }
    else if name.contains("Tech") { "tech" }
    else if name.contains("Quest") { "quest" }
    else { "other" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inventory_is_nonempty_and_consistent() {
        let report = coverage();
        assert!(report.registrations >= 400);
        assert!(report.unique_callbacks > 100);
        assert!(report.rust_implemented >= 20);
        assert_eq!(
            report.rust_authoritative + report.vanilla_authoritative,
            report.registrations
        );
    }
}
