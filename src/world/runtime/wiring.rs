//! Object wiring: `ConnectWire` / `DisconnectAllWires` handling
//! (`WorldServer::handleIncomingPackets`), node connection changes
//! (`Object::addNodeConnection` / `removeNodeConnection`) and the periodic
//! `WireProcessor::process` pass.

use super::*;
use super::scripted_objects::CONTAINER_SCRIPT_KEY;
use crate::gameplay_lua::world_runtime::ObjectFrameState;
use crate::world::wiring::{ConnectWire, DisconnectAllWires, WireConnection, WireDirection, MAX_CONNECTIONS_PER_NODE};
use serde_json::{json, Value as JsonValue};

/// The container behind a `scripted_objects` key, None for an Object.
fn container_of(key: u64) -> Option<u64> {
    (key & CONTAINER_SCRIPT_KEY != 0).then_some(key & !CONTAINER_SCRIPT_KEY)
}

/// Whether an Object config or its parameters declare wire nodes.
pub(super) fn declares_wire_nodes(config: &JsonValue) -> bool {
    ["inputNodes", "outputNodes"].iter()
        .any(|key| config.get(*key).and_then(JsonValue::as_array).is_some_and(|nodes| !nodes.is_empty()))
}

impl RustWorldRuntime {
    /// `atTile<WireEntity>`: the Object or ContainerObject whose root tile is
    /// `location`, as its `scripted_objects` key.
    pub(super) fn wire_object_at(&self, location: [i32; 2]) -> Option<u64> {
        let x = match self.storage.as_ref() {
            Some(storage) => storage.metadata.geometry.xwrap_i32(location[0]),
            None => location[0],
        };
        let root = TilePos::new(x, location[1]);
        self.object_by_root.get(&root).copied().or_else(|| {
            let container_id = self.container_by_space.get(&root)?;
            (self.container_roots.get(container_id) == Some(&root)).then_some(CONTAINER_SCRIPT_KEY | container_id)
        })
    }

    fn wire_entity_id(&self, key: u64) -> Option<i32> {
        match container_of(key) {
            Some(container_id) => self.container_handles.get(&container_id),
            None => self.object_handles.get(&key),
        }.map(|handle| handle.id.0)
    }

    /// Make sure a live Object has its ScriptedObject (preparation is
    /// otherwise lazy, on the next scripted-object tick).
    pub(super) fn ensure_scripted_object(&mut self, object_id: u64) -> bool {
        if self.scripted_objects.contains_key(&object_id) { return true; }
        let Some(entity_id) = self.wire_entity_id(object_id) else { return false; };
        if !self.scripted_checked.insert(object_id) { return false; }
        let prepared = match container_of(object_id) {
            Some(container_id) => self.prepare_scripted_container(container_id, entity_id),
            None => self.prepare_scripted_object(object_id, entity_id),
        };
        match prepared {
            Ok(Some(scripted)) => {
                self.adopt_scripted_object(scripted);
                true
            }
            Ok(None) => false,
            Err(error) => {
                tracing::warn!(object_id, error = %format!("{error:#}"), "Object script/animator could not be prepared; Object stays static");
                false
            }
        }
    }

    /// Whether an Object's type (or its own parameters) declares input or
    /// output wire nodes. Cached per object type for one call site.
    fn object_may_have_wire_nodes(&self, object_id: u64, cache: &mut std::collections::HashMap<String, bool>) -> bool {
        let named = match container_of(object_id) {
            Some(id) => self.containers.as_ref().and_then(|service| service.script_source(id).ok())
                .map(|source| (source.object_name, declares_wire_nodes(&source.parameters))),
            None => self.objects.as_ref().and_then(|service| service.get(object_id))
                .map(|state| (state.object_name.clone(), declares_wire_nodes(&state.parameters))),
        };
        let Some((name, own_nodes)) = named else { return false; };
        if own_nodes { return true; }
        let name = name.to_string();
        if let Some(known) = cache.get(&name) { return *known; }
        let wired = self.root.as_ref()
            .and_then(|root| root.object_database().resolve_config(&name, serde_json::json!({})).ok())
            .map_or(true, |resolved| declares_wire_nodes(&resolved.config));
        cache.insert(name, wired);
        wired
    }

    /// Resolve the entity ids at the other end of every connection
    /// (`getInputNodeIds` / `getOutputNodeIds`). `atTile` finds only what is
    /// loaded: scripts notice a neighbour by the count changing.
    pub(super) fn refresh_wire_entities(&self, frame: &mut ObjectFrameState) {
        for node in frame.input_nodes.iter_mut().chain(frame.output_nodes.iter_mut()) {
            node.connected_entities = node.connections.iter().filter_map(|connection| {
                let object_id = self.wire_object_at(connection.entity_location)?;
                let [x, y] = connection.entity_location;
                if !self.loaded_area_view.position_active([x as f32, y as f32]) { return None; }
                Some((self.wire_entity_id(object_id)?, connection.node_index))
            }).collect();
        }
    }

    /// Change one scripted Object's master state, optionally invoke a script
    /// function on it, then publish. `mutate` returns whether to invoke.
    pub(super) fn update_scripted_object(
        &mut self,
        lua: Option<&mut WorldGameplayLuaRuntime>,
        object_id: u64,
        mutate: impl FnOnce(&mut ObjectFrameState) -> bool,
        function: &str,
        arguments: JsonValue,
    ) -> Result<()> {
        let Some(mut scripted) = self.scripted_objects.remove(&object_id) else { return Ok(()); };
        let result = (|| -> Result<()> {
            let mut frame = scripted.frame.take().context("scripted Object frame missing")?;
            let invoke = mutate(&mut frame);
            self.refresh_wire_entities(&mut frame);
            let callable = invoke && scripted.spec.is_some() && !scripted.script_failed;
            match lua.filter(|lua| callable && lua.has_object_context(scripted.entity_id)) {
                Some(lua) => {
                    let world = self.gameplay_lua_snapshot(WorldStep(self.world_step()))?;
                    let base_gravity = self.world_gravity;
                    let storage = self.storage.as_mut().context("scripted Object requires World storage")?;
                    let mut grid = RuntimeEntityGrid { storage, base_gravity, occupancy: tile_occupancy!(self), edits: None };
                    let mut lender = super::scripted_objects::ScriptedObjectLender { objects: &mut self.scripted_objects, entities: &self.scripted_entities, dirty: &mut self.scripted_dirty };
                    let _lent = lua.lend_objects(&mut lender)?;
                    let outcome = lua.call_object(
                        scripted.entity_id, scripted.unique_id.clone(), scripted.config.clone(), frame,
                        world, function, &arguments, grid.gameplay_tile_view(),
                        Some(self.server_entities.entity_map_mut()),
                    )?;
                    scripted.frame = Some(outcome.object);
                    scripted.unique_id = outcome.unique_id;
                    scripted.script_failed |= outcome.failed;
                }
                None => scripted.frame = Some(frame),
            }
            Ok(())
        })();
        let publish = if scripted.frame.is_some() { self.publish_scripted_object(&mut scripted, None) } else { Ok(false) };
        let smash = scripted.frame.as_mut().and_then(|frame| frame.smash.take());
        if scripted.frame.is_some() {
            self.scripted_objects.insert(object_id, scripted);
        } else {
            self.scripted_entities.remove(&scripted.entity_id);
        }
        result?;
        if publish? {
            if let Some(service) = self.objects.as_ref() { service.persist()?; }
        }
        if let Some(smash) = smash { self.break_scripted(object_id, smash)?; }
        Ok(())
    }

    fn add_node_connection(
        &mut self,
        lua: Option<&mut WorldGameplayLuaRuntime>,
        object_id: u64,
        direction: WireDirection,
        node_index: u64,
        connection: WireConnection,
    ) -> Result<()> {
        self.add_node_connections(lua, object_id, &[(direction, node_index, connection)])
    }

    /// Add connections to one Object's nodes; its script sees one
    /// `onNodeConnectionChange`.
    fn add_node_connections(
        &mut self,
        lua: Option<&mut WorldGameplayLuaRuntime>,
        object_id: u64,
        connections: &[(WireDirection, u64, WireConnection)],
    ) -> Result<()> {
        if !self.ensure_scripted_object(object_id) { return Ok(()); }
        self.update_scripted_object(lua, object_id, |frame| {
            let mut changed = false;
            for (direction, node_index, connection) in connections {
                let nodes = match direction {
                    WireDirection::Input => &mut frame.input_nodes,
                    WireDirection::Output => &mut frame.output_nodes,
                };
                // Vanilla List::at throws for a node the Object does not have.
                let Some(node) = usize::try_from(*node_index).ok().and_then(|index| nodes.get_mut(index)) else {
                    tracing::debug!(object_id, node_index, "wire connection to a missing node ignored");
                    continue;
                };
                if !node.connections.contains(connection) && node.connections.len() < MAX_CONNECTIONS_PER_NODE {
                    node.connections.push(*connection);
                }
                changed = true;
            }
            changed
        }, "onNodeConnectionChange", json!([]))
    }

    fn remove_node_connection(
        &mut self,
        lua: Option<&mut WorldGameplayLuaRuntime>,
        object_id: u64,
        direction: WireDirection,
        node_index: u64,
        connection: WireConnection,
    ) -> Result<()> {
        if !self.ensure_scripted_object(object_id) { return Ok(()); }
        self.update_scripted_object(lua, object_id, |frame| {
            let nodes = match direction {
                WireDirection::Input => &mut frame.input_nodes,
                WireDirection::Output => &mut frame.output_nodes,
            };
            let Some(node) = usize::try_from(node_index).ok().and_then(|index| nodes.get_mut(index)) else {
                return false;
            };
            node.connections.retain(|existing| *existing != connection);
            true
        }, "onNodeConnectionChange", json!([]))
    }

    /// `ConnectWirePacket`: the input-side Object records the output it
    /// listens to and the output-side Object records the input it feeds.
    pub fn connect_wire(&mut self, mut lua: Option<&mut WorldGameplayLuaRuntime>, packet: ConnectWire) -> Result<()> {
        let (Some(source), Some(target)) = (
            self.wire_object_at(packet.input.entity_location),
            self.wire_object_at(packet.output.entity_location),
        ) else {
            return Ok(());
        };
        self.add_node_connection(lua.as_deref_mut(), source, WireDirection::Input, packet.input.node_index, packet.output)?;
        self.add_node_connection(lua, target, WireDirection::Output, packet.output.node_index, packet.input)
    }

    /// `DungeonGeneratorWorld::connectWireGroup`: every wire node whose
    /// absolute position (Object root + node position) is one of the group's
    /// tiles takes part; each output in the group is connected to each input.
    /// Vanilla finds the WireEntities through a query of the tile centre
    /// +-16; the exact node-position test decides, so scanning Object roots
    /// within reach of that box finds the same nodes.
    pub(super) fn connect_dungeon_wire_group(
        &mut self,
        mut lua: Option<&mut WorldGameplayLuaRuntime>,
        group: &[[i32; 2]],
    ) -> Result<()> {
        const REACH: i32 = 24;
        let (width, wrap) = match self.storage.as_ref() {
            Some(storage) => (storage.metadata.geometry.width() as i32, true),
            None => (0, false),
        };
        let xwrap = |x: i32| if wrap && width > 0 { x.rem_euclid(width) } else { x };
        let mut outbounds = Vec::<(u64, WireConnection)>::new();
        let mut inbounds = Vec::<(u64, WireConnection)>::new();
        let mut wired_types = std::collections::HashMap::<String, bool>::new();
        for entry in group {
            let entry = [xwrap(entry[0]), entry[1]];
            let mut found = false;
            for dy in -REACH..=REACH {
                for dx in -REACH..=REACH {
                    let root = TilePos::new(xwrap(entry[0] + dx), entry[1] + dy);
                    let Some(object_id) = self.wire_object_at([root.x, root.y]) else { continue; };
                    // Only Objects with wire nodes can be an endpoint; check that
                    // before preparing the Object's full script state.
                    if !self.object_may_have_wire_nodes(object_id, &mut wired_types) { continue; }
                    if !self.ensure_scripted_object(object_id) { continue; }
                    let Some(frame) = self.scripted_objects.get(&object_id).and_then(|s| s.frame.as_ref()) else { continue; };
                    let at = |node: &crate::gameplay_lua::world_runtime::ObjectWireNode|
                        [xwrap(root.x + node.position[0]), root.y + node.position[1]] == entry;
                    for (index, node) in frame.input_nodes.iter().enumerate() {
                        if at(node) {
                            inbounds.push((object_id, WireConnection { entity_location: [root.x, root.y], node_index: index as u64 }));
                            found = true;
                        }
                    }
                    for (index, node) in frame.output_nodes.iter().enumerate() {
                        if at(node) {
                            outbounds.push((object_id, WireConnection { entity_location: [root.x, root.y], node_index: index as u64 }));
                            found = true;
                        }
                    }
                }
            }
            if !found { tracing::debug!(x = entry[0], y = entry[1], "Dungeon wire endpoint not found"); }
        }
        if outbounds.is_empty() || inbounds.is_empty() {
            tracing::debug!(tiles = group.len(), "Dungeon wires did not make a circuit");
            return Ok(());
        }
        // Every output connects to every input (Vanilla order). The
        // connections are gathered per Object first, so each Object is
        // updated and published once, not once per connection.
        let mut per_object = BTreeMap::<u64, Vec<(WireDirection, u64, WireConnection)>>::new();
        for (out_object, outbound) in &outbounds {
            for (in_object, inbound) in &inbounds {
                per_object.entry(*in_object).or_default().push((WireDirection::Input, inbound.node_index, *outbound));
                per_object.entry(*out_object).or_default().push((WireDirection::Output, outbound.node_index, *inbound));
            }
        }
        for (object_id, connections) in per_object {
            self.add_node_connections(lua.as_deref_mut(), object_id, &connections)?;
        }
        Ok(())
    }

    /// The dungeon wire groups of World generation (Generation.json
    /// `wireGroupGlobal` / `wireGroupLocal` descriptors), connected once
    /// when the World first loads: before any Object script initializes, as
    /// Vanilla's scripts see the wires connected (their sectors reload after
    /// generation). Worlds generated before this existed get them on load.
    pub(super) fn connect_generation_wire_groups(&mut self) -> Result<()> {
        let Some(service) = self.objects.clone() else { return Ok(()); };
        if service.generation_wires_connected() { return Ok(()); }
        let manifest = {
            let storage = self.persistent_storage_mut()?;
            storage.repository.load_generation_manifest(&storage.metadata.world_key)?
        };
        let mut groups = 0usize;
        // First load after generation: WorldServer::init (firstTime) placed
        // the template dungeons with m_generatingDungeon, loading every
        // sector they touch.
        if let Some(manifest) = manifest.as_ref() {
            self.initial_dungeon_regions = manifest.dungeon_stamp_stats.iter()
                .flat_map(|stats| stats.part_bounds.iter().copied()).collect();
        }
        // Vanilla flush order: global groups, then local groups.
        if let Some(manifest) = manifest {
            for family in ["wireGroupGlobal", "wireGroupLocal"] {
                for descriptor in manifest.dungeon_deferred_entities.iter().filter(|d| d.family == family) {
                    let group = dungeon_wire_positions(&descriptor.parameters);
                    if group.is_empty() { continue; }
                    self.connect_dungeon_wire_group(None, &group)?;
                    groups += 1;
                }
            }
        }
        if groups > 0 {
            tracing::info!(world = %self.persistent_storage_mut()?.metadata.world_key, groups, "dungeon wire groups connected");
        }
        service.set_generation_wires_connected()
    }

    /// `DisconnectAllWiresPacket`: drop every connection of one node, on both
    /// ends.
    pub fn disconnect_all_wires(&mut self, mut lua: Option<&mut WorldGameplayLuaRuntime>, packet: DisconnectAllWires) -> Result<()> {
        let Some(object_id) = self.wire_object_at(packet.entity_position) else { return Ok(()); };
        if !self.ensure_scripted_object(object_id) { return Ok(()); }
        let connections = self.scripted_objects.get(&object_id)
            .and_then(|scripted| scripted.frame.as_ref())
            .and_then(|frame| {
                let nodes = match packet.node.direction {
                    WireDirection::Input => &frame.input_nodes,
                    WireDirection::Output => &frame.output_nodes,
                };
                usize::try_from(packet.node.node_index).ok().and_then(|index| nodes.get(index))
            })
            .map(|node| node.connections.clone())
            .unwrap_or_default();
        let this_end = WireConnection { entity_location: packet.entity_position, node_index: packet.node.node_index };
        for connection in connections {
            self.remove_node_connection(lua.as_deref_mut(), object_id, packet.node.direction, packet.node.node_index, connection)?;
            if let Some(other) = self.wire_object_at(connection.entity_location) {
                self.remove_node_connection(
                    lua.as_deref_mut(), other, packet.node.direction.other(), connection.node_index, this_end,
                )?;
            }
        }
        Ok(())
    }

    /// `fidelitySettings.medium.wiringUpdate` [period, phase].
    fn wiring_cadence(&mut self) -> (u64, u64) {
        if let Some(cadence) = self.wiring_cadence { return cadence; }
        let cadence = self.root.as_ref()
            .and_then(|root| root.assets().read_json("/worldserver.config").ok())
            .and_then(|config| {
                let timing = config.pointer("/fidelitySettings/medium/wiringUpdate")?.as_array()?.clone();
                Some((timing.first()?.as_u64()?, timing.get(1)?.as_u64()?))
            })
            .filter(|(period, _)| *period > 0)
            .unwrap_or((1, 0));
        self.wiring_cadence = Some(cadence);
        cadence
    }

    /// `WireProcessor::process`: snapshot every output, then OR the
    /// connected outputs into each input and notify scripts of changes.
    /// Connections to a tile with no Object are removed, as Vanilla removes
    /// connections whose other end cannot be loaded.
    /// WireProcessor::loadNetwork for the wire network of every loaded wire
    /// entity: all its sectors load at a shared TTL. Returns the wire
    /// entities of those networks, or None without a loaded area (everything
    /// is live).
    fn load_wire_networks(&mut self) -> Option<BTreeSet<u64>> {
        let revision = self.loaded_area.as_ref()?.revision();
        let mut seen = BTreeSet::new();
        for start in self.loaded_objects().iter().filter(|key| self.wired_objects.contains(key)).copied().collect::<Vec<_>>() {
            if !seen.insert(start) { continue; }
            let mut network = vec![start];
            let mut sectors = BTreeSet::new();
            let mut index = 0;
            while index < network.len() {
                let Some(frame) = self.scripted_objects.get(&network[index]).and_then(|s| s.frame.as_ref()) else { index += 1; continue; };
                index += 1;
                sectors.extend(self.loaded_area.as_ref()?.sector_for([frame.tile_position[0] as f32, frame.tile_position[1] as f32]));
                let ends = frame.input_nodes.iter().chain(frame.output_nodes.iter())
                    .flat_map(|node| node.connections.iter().map(|connection| connection.entity_location)).collect::<Vec<_>>();
                for end in ends {
                    // Connections to missing wire entities are dropped later.
                    let Some(next) = self.wire_object_at(end) else { continue; };
                    if seen.contains(&next) || !self.ensure_scripted_object(next) || !self.wired_objects.contains(&next) { continue; }
                    seen.insert(next);
                    network.push(next);
                }
            }
            self.loaded_area.as_mut()?.load_wire_network(&sectors);
        }
        if self.loaded_area.as_ref()?.revision() != revision { self.publish_loaded_area(); }
        Some(seen)
    }

    pub(super) fn tick_wiring(&mut self, mut lua: Option<&mut WorldGameplayLuaRuntime>, step: WorldStep) -> Result<()> {
        let (period, phase) = self.wiring_cadence();
        if step.0 % period != phase % period { return Ok(()); }

        let loaded_networks = self.load_wire_networks();
        let mut outputs = BTreeMap::<[i32; 2], Vec<bool>>::new();
        let mut wired = Vec::new();
        // WireProcessor::process works on live wire entities only.
        for object_id in loaded_networks.as_ref().unwrap_or(&self.wired_objects) {
            let Some(frame) = self.scripted_objects.get(object_id).and_then(|s| s.frame.as_ref()) else { continue; };
            outputs.insert(frame.tile_position, frame.output_nodes.iter().map(|node| node.level).collect());
            wired.push(*object_id);
        }
        for object_id in wired {
            // Dangling connections.
            let dangling = {
                let Some(frame) = self.scripted_objects.get(&object_id).and_then(|s| s.frame.as_ref()) else { continue; };
                let mut dangling = Vec::new();
                for (direction, nodes) in [(WireDirection::Input, &frame.input_nodes), (WireDirection::Output, &frame.output_nodes)] {
                    for (index, node) in nodes.iter().enumerate() {
                        for connection in &node.connections {
                            if self.wire_object_at(connection.entity_location).is_none() {
                                dangling.push((direction, index as u64, *connection));
                            }
                        }
                    }
                }
                dangling
            };
            for (direction, index, connection) in dangling {
                self.remove_node_connection(lua.as_deref_mut(), object_id, direction, index, connection)?;
            }

            // Object::evaluate.
            let changes = {
                let Some(frame) = self.scripted_objects.get(&object_id).and_then(|s| s.frame.as_ref()) else { continue; };
                frame.input_nodes.iter().enumerate().filter_map(|(index, node)| {
                    let next = node.connections.iter().any(|connection| {
                        let location = match self.storage.as_ref() {
                            Some(storage) => [storage.metadata.geometry.xwrap_i32(connection.entity_location[0]), connection.entity_location[1]],
                            None => connection.entity_location,
                        };
                        outputs.get(&location)
                            .and_then(|levels| levels.get(usize::try_from(connection.node_index).ok()?))
                            .copied()
                            .unwrap_or(false)
                    });
                    (next != node.level).then_some((index, next))
                }).collect::<Vec<_>>()
            };
            for (index, level) in changes {
                self.update_scripted_object(lua.as_deref_mut(), object_id, |frame| {
                    if let Some(node) = frame.input_nodes.get_mut(index) { node.level = level; }
                    true
                }, "onInputNodeChange", json!([{"node": index, "level": level}]))?;
            }
        }
        Ok(())
    }
}

/// `positions` of a dungeon wire group descriptor (`[[x, y], ...]`).
pub(super) fn dungeon_wire_positions(parameters: &JsonValue) -> Vec<[i32; 2]> {
    parameters.get("positions").and_then(JsonValue::as_array).into_iter().flatten().filter_map(|p| {
        let p = p.as_array()?;
        Some([i32::try_from(p.first()?.as_i64()?).ok()?, i32::try_from(p.get(1)?.as_i64()?).ok()?])
    }).collect()
}

