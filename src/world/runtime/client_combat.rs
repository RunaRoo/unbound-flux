//! Non-authoritative client entity mirrors used by the server DamageManager.
use super::*;
use crate::entity::client_wire::{ClientProjectile, ClientVehicle, Player, PlayerSchema};
use crate::entity::physics::force_regions::ForceRegionEntry;

pub(super) enum Mirror {
    Player(Box<Player>),
    Projectile(Box<ClientProjectile>),
    /// The slave of a client-mastered vehicle (the mech).
    Vehicle(Box<ClientVehicle>),
}
pub(super) struct Entry {
    owner: u16,
    mirror: Mirror,
}
#[derive(Default)]
pub(super) struct ClientCombatRuntime {
    schema: Option<Arc<PlayerSchema>>,
    live: BTreeMap<i32, Entry>,
    protected: BTreeSet<u16>,
}
impl ClientCombatRuntime {
    /// Client players anchored to an entity: (player, anchorable, position).
    pub(super) fn player_anchors(&self) -> impl Iterator<Item = (i32, i32, usize)> + '_ {
        self.live.iter().filter_map(|(id, entry)| match &entry.mirror {
            Mirror::Player(player) if player.valid() => player.movement.anchor.map(|(e, i)| (*id, e, i)),
            _ => None,
        })
    }
    /// Where a connection's Player is (its mirrored MovementController).
    pub(super) fn player_position(&self, owner: u16) -> Option<Vec2<f32>> {
        self.live.values().find_map(|entry| match &entry.mirror {
            Mirror::Player(player) if entry.owner == owner && player.valid() => Some(player.movement.position),
            _ => None,
        })
    }
    pub(super) fn player(&self, entity_id: i32) -> Option<&Player> {
        match &self.live.get(&entity_id)?.mirror {
            Mirror::Player(player) if player.valid() => Some(player),
            _ => None,
        }
    }
    /// Every mirrored Player's position, by entity id.
    fn player_positions(&self) -> BTreeMap<i32, Vec2<f32>> {
        self.live.iter().filter_map(|(id, entry)| match &entry.mirror {
            Mirror::Player(player) if player.valid() => Some((*id, player.movement.position)),
            _ => None,
        }).collect()
    }
    /// Client-mastered vehicles: (entity, vehicle name, position).
    pub(super) fn vehicles(&self) -> impl Iterator<Item = (i32, &str, Vec2<f32>)> + '_ {
        self.live.iter().filter_map(|(id, entry)| match &entry.mirror {
            Mirror::Vehicle(v) if v.valid() => Some((*id, v.name.as_str(), v.movement.position)),
            _ => None,
        })
    }
    /// `Vehicle::loungeAnchor` of every client-mastered vehicle slave.
    pub(super) fn vehicle_anchors(&self) -> impl Iterator<Item = (i32, Vec<Option<crate::entity::environment::LoungeAnchor>>)> + '_ {
        self.live.iter().filter_map(|(id, entry)| match &entry.mirror {
            Mirror::Vehicle(v) if v.valid() => Some((*id, v.state.lounge_anchors())),
            _ => None,
        })
    }
    /// `Vehicle::movingCollision` of every client-mastered vehicle slave.
    pub(super) fn moving_collisions(&self) -> impl Iterator<Item = (i32, Vec<Option<crate::entity::physics::moving_collisions::PhysicsMovingCollision>>)> + '_ {
        self.live.iter().filter_map(|(id, entry)| match &entry.mirror {
            Mirror::Vehicle(v) if v.valid() => Some((*id, v.state.moving_collisions())),
            _ => None,
        })
    }
    /// The current network state of every mirrored entity, for a client that
    /// enters the World now.
    pub(super) fn full_states(&self) -> impl Iterator<Item = (i32, Vec<u8>)> + '_ {
        self.live.iter().filter_map(|(id, entry)| Some((*id, match &entry.mirror {
            Mirror::Player(p) => p.full_state(),
            Mirror::Projectile(p) => p.full_state(),
            Mirror::Vehicle(v) => v.full_state(),
        }?)))
    }
    pub(super) fn remove(&mut self, id: i32) {
        self.live.remove(&id);
    }
    pub(super) fn detach(&mut self, owner: u64) {
        self.live.retain(|_, e| u64::from(e.owner) != owner);
        if let Ok(owner) = u16::try_from(owner) {
            self.protected.remove(&owner);
        }
    }
    pub(super) fn apply(&mut self, id: i32, owner: u16, data: &[u8]) {
        let Some(entry) = self.live.get_mut(&id).filter(|e| e.owner == owner) else {
            return;
        };
        let was_valid = match &entry.mirror {
            Mirror::Player(p) => p.valid(),
            Mirror::Projectile(p) => p.valid(),
            Mirror::Vehicle(v) => v.valid(),
        };
        let result = match &mut entry.mirror {
            Mirror::Player(player) => {
                player.apply(data, self.schema.as_deref().expect("player mirror schema"))
            }
            Mirror::Projectile(projectile) => projectile.apply(data),
            Mirror::Vehicle(vehicle) => vehicle.apply(data),
        };
        if let Err(error) = result {
            match &mut entry.mirror {
                Mirror::Player(p) => p.invalidate(),
                Mirror::Projectile(p) => p.invalidate(),
                Mirror::Vehicle(v) => v.invalidate(),
            }
            if was_valid {
                tracing::warn!(entity_id=id,%error,"client combat mirror rejected network state; full baseline required");
            }
        }
    }
    pub(super) fn tick(&mut self, dt: f32) {
        for entry in self.live.values_mut() {
            match &mut entry.mirror {
                Mirror::Player(p) => p.tick(dt),
                Mirror::Projectile(p) => p.tick(dt),
                Mirror::Vehicle(_) => {}
            }
        }
    }
    pub(super) fn combatants(
        &self,
        geometry: WorldGeometry,
    ) -> Result<Vec<crate::combat::Combatant>> {
        let mut out = Vec::new();
        for (&id, entry) in &self.live {
            let c = match &entry.mirror {
                Mirror::Player(p) => {
                    p.combatant(id, entry.owner, self.protected.contains(&entry.owner))
                }
                Mirror::Projectile(p) => p.combatant(id, entry.owner, geometry)?,
                Mirror::Vehicle(v) => v.combatant(id, entry.owner),
            };
            if let Some(c) = c {
                out.push(c);
            }
        }
        Ok(out)
    }
    pub(super) fn force_regions(&self) -> Vec<ForceRegionEntry> {
        let mut out = Vec::new();
        for (&id, entry) in &self.live {
            let forces = match &entry.mirror {
                Mirror::Player(p) => p.force_regions(),
                Mirror::Projectile(p) => Ok(p.force_regions()),
                Mirror::Vehicle(v) => Ok(if v.valid() { v.state.force_regions() } else { Vec::new() }),
            };
            match forces {
                Ok(forces) => {
                    for region in forces {
                        out.push(ForceRegionEntry {
                            owner: id,
                            bound_box: region.bound_box(),
                            region,
                        });
                    }
                }
                Err(error) => tracing::warn!(entity_id=id,%error,"invalid client force region"),
            }
        }
        out
    }
}
impl RustWorldRuntime {
    /// Hand the mirrored Player positions to the entity runtime, which is
    /// where scripts, AI, drops, projectiles and the loaded area read them.
    pub(super) fn sync_player_positions(&mut self) {
        self.server_entities.set_player_positions(self.client_combat.player_positions());
    }
    pub(crate) fn set_client_combat_protected(&mut self, owner: u64, protected: bool) {
        if let Ok(owner) = u16::try_from(owner) {
            if protected {
                self.client_combat.protected.insert(owner);
            } else {
                self.client_combat.protected.remove(&owner);
            }
        }
    }
    pub(super) fn prepare_client_combat(
        &mut self,
        create: &EntityCreate,
    ) -> Result<Option<Mirror>> {
        let Some(root) = self.root.clone() else {
            return Ok(None);
        };
        match create.entity_type {
            crate::entity::EntityType::Player => {
                if self.client_combat.schema.is_none() {
                    self.client_combat.schema = Some(Arc::new(PlayerSchema::new(root)?));
                }
                let schema = self.client_combat.schema.as_ref().unwrap();
                let mut player = Player::new(schema)?;
                player.apply(&create.first_net_state, schema)?;
                player.tick(0.0);
                Ok(Some(Mirror::Player(Box::new(player))))
            }
            crate::entity::EntityType::Projectile => {
                let db = self.projectile_database()?;
                let mut projectile =
                    ClientProjectile::new(&create.store_data, &db, self.geometry())?;
                projectile.apply(&create.first_net_state)?;
                Ok(Some(Mirror::Projectile(Box::new(projectile))))
            }
            crate::entity::EntityType::Vehicle => {
                let mut vehicle = ClientVehicle::new(&create.store_data, &root)?;
                vehicle.apply(&create.first_net_state)?;
                Ok(Some(Mirror::Vehicle(Box::new(vehicle))))
            }
            _ => Ok(None),
        }
    }
    pub(super) fn commit_client_combat(&mut self, id: i32, owner: u16, mirror: Option<Mirror>) {
        self.client_combat.remove(id);
        if let Some(mirror) = mirror {
            self.client_combat.live.insert(id, Entry { owner, mirror });
        }
        self.sync_player_positions();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignored_foreign_destroy_preserves_combat_baseline_until_owner_removes_it() {
        let mut world = RustWorldRuntime::ephemeral(
            crate::game::WorldId::parse("InstanceWorld:combat-lifecycle:-:-").unwrap(),
        );
        world.attach_client(1).unwrap();
        world.attach_client(2).unwrap();
        let id = -65536;
        let mut store = crate::network::protocol::data_stream::DataWriter::new();
        store.write_string("00112233445566778899aabbccddeeff");
        store.write_string("test");
        store.write_i32(0);
        store.write_string("Fixture");
        store.write_string("human");
        store.write_u8(0);
        for _ in 0..13 {
            store.write_string("");
        }
        for _ in 0..4 {
            store.write_f32(0.0);
        }
        store.write_u32(0);
        store.write_bool(false);
        world
            .register_client_entity(
                1,
                EntityCreate {
                    entity_type: crate::entity::EntityType::Player,
                    entity_id: id,
                    store_data: store.into_inner(),
                    first_net_state: vec![1],
                },
            )
            .unwrap();
        let (schema, player) = crate::entity::client_wire::tests::player_fixture();
        world.client_combat.schema = Some(Arc::new(schema));
        world.commit_client_combat(id, 1, Some(Mirror::Player(Box::new(player))));
        // Who enters after a change gets the state with that change.
        let change = |state: u8| EntityUpdateSet { for_connection: 1, deltas: BTreeMap::from([(id, vec![0, 1, state, 0])]) };
        world.apply_client_entity_updates(1, change(5)).unwrap();
        let late = world.attach_client(3).unwrap();
        let state = EntityCreate::decode(&late.packets[0].payload).unwrap().first_net_state;
        assert_eq!(state[..2], [1, 5]);
        assert_eq!(Some(state), world.client_combat.player(id).unwrap().full_state());
        // Without a known state the player is left out, not sent wrongly.
        world.apply_client_entity_updates(1, EntityUpdateSet { for_connection: 1, deltas: BTreeMap::from([(id, vec![0, 200])]) }).unwrap();
        assert!(world.attach_client(3).unwrap().packets.is_empty());
        let (_, player) = crate::entity::client_wire::tests::player_fixture();
        world.commit_client_combat(id, 1, Some(Mirror::Player(Box::new(player))));
        let destroy = EntityDestroy {
            entity_id: id,
            final_net_state: Vec::new(),
            death: false,
        };
        assert!(
            world
                .destroy_client_entity(2, destroy.clone())
                .unwrap()
                .packets
                .is_empty()
        );
        assert_eq!(
            world
                .client_combat
                .combatants(WorldGeometry::new(64, 64))
                .unwrap()
                .len(),
            1
        );
        world.destroy_client_entity(1, destroy).unwrap();
        assert!(world.client_combat.live.is_empty());
    }
}
