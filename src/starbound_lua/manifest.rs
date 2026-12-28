//! Audited Vanilla callback manifest.
//!
//! This is intentionally data, not an implementation.  It gives 0.36 one
//! canonical checklist for parity tests and prevents individual script hosts
//! from quietly inventing their own Root / utility subsets.

pub const VANILLA_BASE_NAMESPACES: &[&str] = &["sb", "root"];

pub const VANILLA_ROOT_CALLBACKS: &[&str] = &[
    "assetJson",
    "makeCurrentVersionedJson",
    "loadVersionedJson",
    "evalFunction",
    "evalFunction2",
    "imageSize",
    "imageSpaces",
    "nonEmptyRegion",
    "npcConfig",
    "projectileGravityMultiplier",
    "projectileConfig",
    "recipesForItem",
    "itemType",
    "itemTags",
    "itemHasTag",
    "itemConfig",
    "createItem",
    "tenantConfig",
    "getMatchingTenants",
    "liquidStatusEffects",
    "generateName",
    "questConfig",
    "npcPortrait",
    "npcVariant",
    "monsterPortrait",
    "isTreasurePool",
    "createTreasure",
    "materialMiningSound",
    "materialFootstepSound",
    "materialConfig",
    "modConfig",
    "liquidConfig",
    "liquidName",
    "liquidId",
    "monsterSkillParameter",
    "monsterParameters",
    "monsterMovementSettings",
    "createBiome",
    "materialHealth",
    "techType",
    "hasTech",
    "techConfig",
    "treeStemDirectory",
    "treeFoliageDirectory",
    "collection",
    "collectables",
    "elementalResistance",
    "dungeonMetadata",
    "systemObjectTypeConfig",
    "itemDescriptorsMatch",
];

pub const VANILLA_UTILITY_CALLBACKS: &[&str] = &[
    "nrand",
    "makeUuid",
    "logInfo",
    "logWarn",
    "logError",
    "setLogMap",
    "printJson",
    "print",
    "interpolateSinEase",
    "replaceTags",
    "jsonMerge",
    "jsonQuery",
    "makeRandomSource",
    "makePerlinSource",
    "staticRandomI32",
    "staticRandomI32Range",
    "staticRandomDouble",
    "staticRandomDoubleRange",
];

/// Callback tables observed in Vanilla's entity/gameplay components.  `sb` and
/// `root` are installed by LuaBaseComponent; these are composed on top per
/// context.  There is no single process-global gameplay table/state.
pub const VANILLA_CONTEXT_NAMESPACES: &[&str] = &[
    "CommandProcessor",
    "activeItem",
    "activeItemAnimation",
    "animationConfig",
    "animator",
    "behavior",
    "celestial",
    "config",
    "effect",
    "entity",
    "fireableItem",
    "item",
    "localAnimator",
    "mcontroller",
    "message",
    "monster",
    "npc",
    "object",
    "objectAnimator",
    "physics",
    "player",
    "playerCompanions",
    "projectile",
    "quest",
    "script",
    "stagehand",
    "statistics",
    "status",
    "tech",
    "universe",
    "vehicle",
    "world",
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn unique(values: &[&str]) -> bool {
        values.iter().copied().collect::<BTreeSet<_>>().len() == values.len()
    }

    #[test]
    fn vanilla_manifests_are_unique() {
        assert!(unique(VANILLA_ROOT_CALLBACKS));
        assert!(unique(VANILLA_UTILITY_CALLBACKS));
        assert!(unique(VANILLA_CONTEXT_NAMESPACES));
        assert_eq!(VANILLA_ROOT_CALLBACKS.len(), 50);
        assert_eq!(VANILLA_UTILITY_CALLBACKS.len(), 18);
    }
}
