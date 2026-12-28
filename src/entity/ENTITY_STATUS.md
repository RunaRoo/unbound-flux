# Entity status — 0.38.0-alpha.29

The canonical project status is [docs/STATUS.md](../../docs/STATUS.md).
This file summarizes source coverage, not verified live Vanilla parity.

Implemented in Rust: Monster/Critter and NPC entities, protocol-747
netStore/NetElement writers, interest replication, behavior trees, A*,
actor physics, status Lua, combat, knockout/death/drop handling,
projectiles and their Lua, NPC identity/equipment/chat/interaction,
and server-owned ActiveItems. Objects, wiring, lounge anchors, plants,
containers and item drops have dedicated runtime services.

alpha.28 adds NPC shield queries, tool force regions in server physics,
cross-hand Lua calls, current script updateDt and retained item storage.
See [the validation notes](../../docs/validation/ALPHA28_TOOL_COMBAT.md).

alpha.29 adds Player ToolUser/ActiveItem and client projectile combat
mirrors, server PvP decisions and owner routing. See
[PvP validation](../../docs/validation/ALPHA29_PVP.md). Client-master Lua
and physics continue to execute on the owning client.

Still open: live PvP acceptance, armor/tool status effects for NPCs, NPC offered-quest descriptor wire,
chat EmoteProcessor, Monster/NPC disk persistence and Lua storage across
restart, colony lifecycle, Stagehands, vehicles/moving collisions, crew
and complete ship/mission progression. Player physics remains client-owned
as in Vanilla; Rust decoders must not rerun Player ActiveItem Lua.
