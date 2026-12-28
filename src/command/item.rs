//! Unified administrative surface for the typed item gameplay services.
//!
//! The command intentionally exposes the Flux-side authoritative ledger and
//! persistent World services. Commands that cannot yet reconcile arbitrary
//! stock-client Player inventory NetElements say so rather than claiming that
//! the client UI has become server-mastered.

use crate::{
    game::Vec2,
    root::ItemDescriptor,
    world::w2::W2Services,
};
use anyhow::{bail, Context, Result};
use serde_json::{Map as JsonMap, Value as JsonValue};
use std::collections::BTreeSet;

#[derive(Debug, Default)]
pub struct ItemCommandResult {
    pub message: String,
    pub client_grants: Vec<ItemDescriptor>,
}

pub fn execute_player(
    arguments: &str,
    connection_id: u64,
    player_uuid: &str,
    player_entity_id: i32,
    world: &str,
    origin: Vec2<f32>,
    services: &W2Services,
) -> Result<ItemCommandResult> {
    let (action, tail) = split_command(arguments);
    match action.as_str() {
        "" | "inventory" => {
            let snapshot = services.inventories().snapshot(player_uuid)?;
            Ok(ItemCommandResult { message: serde_json::to_string_pretty(&snapshot)?, client_grants: Vec::new() })
        }
        "config" => {
            let (descriptor, _) = parse_descriptor_tail(tail, false)?;
            let config = services.root().items().resolve_config(&descriptor, None, None)?.to_root_json();
            Ok(ItemCommandResult { message: serde_json::to_string_pretty(&config)?, client_grants: Vec::new() })
        }
        "give" => {
            let (descriptor, _) = parse_descriptor_tail(tail, false)?;
            let stacks = services.root().items().create_stacks(&descriptor)?;
            let client_grants = stacks.iter().map(|item| item.descriptor()).collect::<Vec<_>>();
            services.inventories().with_transaction(player_uuid, |inventory| {
                for item in stacks.iter().cloned() {
                    if let Some(overflow) = inventory.add_stack(item)? {
                        bail!("authoritative Player inventory cannot fit {} x{}", overflow.name(), overflow.count());
                    }
                }
                Ok(())
            })?;
            Ok(ItemCommandResult {
                message: format!("Granted {} x{} to the persistent Flux inventory ledger and sent exact GiveItem packets.", descriptor.name(), descriptor.count()),
                client_grants,
            })
        }
        "recipes" => {
            let output = tail.trim();
            if output.is_empty() { bail!("Usage: /item recipes <output-item>"); }
            let recipes = services.root().items().recipes().recipes_for_output(output);
            if recipes.is_empty() {
                return Ok(ItemCommandResult { message: format!("No recipe produces '{output}'."), client_grants: Vec::new() });
            }
            let value = recipes.iter().map(|recipe| recipe.to_json()).collect::<Vec<_>>();
            Ok(ItemCommandResult { message: serde_json::to_string_pretty(&value)?, client_grants: Vec::new() })
        }
        "craft" => {
            let mut parts = tail.split_whitespace();
            let output = parts.next().context("Usage: /item craft <output-item> [count] [group ...]")?;
            let crafts = parts.next().map(str::parse::<u64>).transpose()?.unwrap_or(1);
            let groups = parts.map(str::to_owned).collect::<BTreeSet<_>>();
            let descriptor = ItemDescriptor::new(output, 1, JsonValue::Object(JsonMap::new()))?;
            let result = services.crafting().craft_output(
                player_uuid, &descriptor, crafts,
                (!groups.is_empty()).then_some(&groups), true,
            )?;
            Ok(ItemCommandResult {
                message: format!(
                    "Crafted {} x{} through recipe {} in the persistent Flux ledger. Stock Player-inventory NetElement reconciliation remains the client-visible boundary.",
                    result.output.name(), result.output.count(), result.recipe_source
                ),
                client_grants: Vec::new(),
            })
        }
        "use" => {
            let (descriptor, _) = parse_descriptor_tail(tail, true)?;
            let result = services.crafting().use_item(player_uuid, &descriptor)?;
            Ok(ItemCommandResult {
                message: serde_json::to_string_pretty(&result)?,
                client_grants: Vec::new(),
            })
        }
        "treasure" => {
            let mut parts = tail.split_whitespace();
            let pool = parts.next().context("Usage: /item treasure <pool> [level] [seed]")?;
            let level = parts.next().map(str::parse::<f32>).transpose()?.unwrap_or(1.0);
            let seed = parts.next().map(str::parse::<u64>).transpose()?.unwrap_or(0);
            if parts.next().is_some() { bail!("Usage: /item treasure <pool> [level] [seed]"); }
            if !level.is_finite() || level < 0.0 { bail!("treasure level must be finite and non-negative"); }
            let items = services.root().treasure().create_treasure(pool, level, seed)?;
            let client_grants = items.iter().map(|item| item.descriptor()).collect::<Vec<_>>();
            services.inventories().with_transaction(player_uuid, |inventory| {
                for item in items.iter().cloned() {
                    if let Some(overflow) = inventory.add_stack(item)? {
                        bail!("treasure does not fit inventory: {} x{}", overflow.name(), overflow.count());
                    }
                }
                Ok(())
            })?;
            Ok(ItemCommandResult {
                message: format!("Generated {} deterministic treasure stack(s) from '{pool}'.", client_grants.len()),
                client_grants,
            })
        }
        "drops" => execute_drops(
            tail, connection_id, player_uuid, player_entity_id, world, origin, services,
        ),
        "containers" => execute_containers(tail, player_uuid, world, origin, services),
        other => bail!("Unknown /item subcommand '{other}'. Use /help item."),
    }
}

fn execute_drops(
    tail: &str,
    connection_id: u64,
    player_uuid: &str,
    player_entity_id: i32,
    world: &str,
    origin: Vec2<f32>,
    services: &W2Services,
) -> Result<ItemCommandResult> {
    let (action, rest) = split_command(tail);
    match action.as_str() {
        "" | "list" => Ok(ItemCommandResult {
            message: serde_json::to_string_pretty(&services.item_drops(world)?.list())?,
            client_grants: Vec::new(),
        }),
        "spawn" => {
            let (descriptor, _) = parse_descriptor_tail(rest, false)?;
            let state = services.spawn_item_drop(
                world, descriptor, origin, Vec2::new(0.0, 0.0), false, 0.0,
            )?;
            Ok(ItemCommandResult {
                message: format!("Spawned live persistent ItemDrop {} at {:.1}, {:.1}.", state.id, origin.x, origin.y),
                client_grants: Vec::new(),
            })
        }
        "pickup" => {
            let id = rest.trim().parse::<u64>().context("Usage: /item drops pickup <id>")?;
            if player_entity_id == 0 { bail!("Player entity is not registered yet"); }
            let descriptor = services.pickup_item_drop_by_id(
                world, connection_id, id, player_uuid, player_entity_id,
            )?;
            Ok(ItemCommandResult {
                message: format!("Picked up ItemDrop {id} into the persistent ledger."),
                client_grants: vec![descriptor],
            })
        }
        "remove" => {
            let id = rest.trim().parse::<u64>().context("Usage: /item drops remove <id>")?;
            let removed = services.remove_item_drop(world, id)?;
            Ok(ItemCommandResult {
                message: removed.map_or_else(|| format!("ItemDrop {id} did not exist."), |item| format!("Removed ItemDrop {id}: {} x{}.", item.name(), item.count())),
                client_grants: Vec::new(),
            })
        }
        other => bail!("Unknown /item drops subcommand '{other}'"),
    }
}

fn execute_containers(
    tail: &str,
    player_uuid: &str,
    world: &str,
    origin: Vec2<f32>,
    services: &W2Services,
) -> Result<ItemCommandResult> {
    let (action, rest) = split_command(tail);
    let containers = services.containers(world)?;
    match action.as_str() {
        "" | "list" => Ok(ItemCommandResult {
            message: serde_json::to_string_pretty(&containers.list())?, client_grants: Vec::new(),
        }),
        "create" => {
            let mut parts = rest.split_whitespace();
            let object = parts.next().context("Usage: /item containers create <object> <slots> [treasure-pool] [level] [seed]")?;
            let slots = parts.next().context("container slot count is required")?.parse::<usize>()?;
            let pool = parts.next().map(str::to_owned);
            let level = parts.next().map(str::parse::<f32>).transpose()?.unwrap_or(1.0);
            let seed = parts.next().map(str::parse::<u64>).transpose()?.unwrap_or(0);
            if parts.next().is_some() { bail!("Usage: /item containers create <object> <slots> [treasure-pool] [level] [seed]"); }
            let pools = pool.into_iter().collect::<Vec<_>>();
            let result = containers.create(
                object, [origin.x.floor() as i32, origin.y.floor() as i32], slots,
                &[], &pools, level, seed,
            )?;
            Ok(ItemCommandResult {
                message: format!("Created persistent container {} with {} overflow stack(s). Stock Object/container UI state remains a separate promotion gate.", result.container.id, result.overflow.len()),
                client_grants: Vec::new(),
            })
        }
        "show" => {
            let id = rest.trim().parse::<u64>().context("Usage: /item containers show <id>")?;
            Ok(ItemCommandResult { message: serde_json::to_string_pretty(&containers.snapshot(id)?)?, client_grants: Vec::new() })
        }
        "put" => {
            let mut parts = rest.splitn(2, char::is_whitespace);
            let id = parts.next().context("Usage: /item containers put <id> <item> [count] [parameters-json]")?.parse::<u64>()?;
            let descriptor_tail = parts.next().context("container put item is required")?;
            let (descriptor, _) = parse_descriptor_tail(descriptor_tail, false)?;
            let snapshot = containers.put_from_player(id, player_uuid, &descriptor)?;
            Ok(ItemCommandResult { message: format!("Container {} revision {} accepted {} x{} in the Flux ledger.", id, snapshot.revision, descriptor.name(), descriptor.count()), client_grants: Vec::new() })
        }
        "take" => {
            let mut parts = rest.split_whitespace();
            let id = parts.next().context("Usage: /item containers take <id> <slot> [count]")?.parse::<u64>()?;
            let slot = parts.next().context("container slot is required")?.parse::<usize>()?;
            let count = parts.next().map(str::parse::<u64>).transpose()?.unwrap_or(u64::MAX);
            if parts.next().is_some() { bail!("Usage: /item containers take <id> <slot> [count]"); }
            let descriptor = containers.take_to_player(id, slot, count, player_uuid)?;
            Ok(ItemCommandResult { message: format!("Transferred {} x{} from container {id}.", descriptor.name(), descriptor.count()), client_grants: vec![descriptor] })
        }
        "remove" => {
            let id = rest.trim().parse::<u64>().context("Usage: /item containers remove <id>")?;
            let items = containers.remove(id)?;
            Ok(ItemCommandResult { message: format!("Removed container {id}; {} stored stack(s) returned for caller-directed drop creation.", items.len()), client_grants: Vec::new() })
        }
        other => bail!("Unknown /item containers subcommand '{other}'"),
    }
}

fn parse_descriptor_tail(value: &str, force_single: bool) -> Result<(ItemDescriptor, &str)> {
    let value = value.trim();
    if value.is_empty() { bail!("item name is required"); }
    let mut split = value.splitn(2, char::is_whitespace);
    let name = split.next().expect("non-empty item name");
    let rest = split.next().unwrap_or("").trim();
    let mut count = 1u64;
    let mut parameters_text = rest;
    if !force_single && !rest.is_empty() && !rest.starts_with('{') {
        let mut count_split = rest.splitn(2, char::is_whitespace);
        let candidate = count_split.next().unwrap_or("");
        if let Ok(parsed) = candidate.parse::<u64>() {
            count = parsed;
            parameters_text = count_split.next().unwrap_or("").trim();
        }
    }
    if force_single { count = 1; }
    let parameters = if parameters_text.is_empty() {
        JsonValue::Object(JsonMap::new())
    } else {
        let value: JsonValue = serde_json::from_str(parameters_text).context("parse item parameters JSON")?;
        if !value.is_object() { bail!("item parameters must be a JSON object"); }
        value
    };
    Ok((ItemDescriptor::new(name, count, parameters)?, ""))
}

fn split_command(value: &str) -> (String, &str) {
    let value = value.trim();
    let (head, tail) = value.split_once(char::is_whitespace).unwrap_or((value, ""));
    (head.to_ascii_lowercase(), tail.trim())
}
