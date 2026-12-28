# Decisions

Choices that are easy to undo by accident. Append; do not rewrite history.
If a decision is reversed, add a new entry that says so and why.

| Date | Decision | Why | Where |
|---|---|---|---|
| 2026-11-14 | In-flight PlantDrop is not persisted | Vanilla PlantDrop has no disk store either | |
| 2026-11-15 | Item aging uses a fresh Lua VM per call | Vanilla ItemDatabase::ageItem builds a new context per item; isolation beats speed until measured | |
| 2026-11-17 | Scripted containers live in `scripted_objects` under key `CONTAINER_SCRIPT_KEY (1<<63) | containerId` | Object and Container ids come from separate registries | src/world/runtime/scripted_objects.rs |
| 2026-11-17 | A scripted container publishes one Object model that includes its 4 Container NetElements; Container wire deltas fold into it | Two publishers on one entity overwrite each other's join snapshot | alpha55 |
| 2026-11-17 | Container Object TileEntity authority is compiled from ObjectConfig when the entity registers and is not stored; tile damage is transient | Vanilla rebuilds it from config and does not store tile damage | src/world/runtime/container_tiles.rs |
| 2026-11-17 | Commands keep Flux's own names; `admin` is console/RCON only | Project principle | src/command/registry.rs |
