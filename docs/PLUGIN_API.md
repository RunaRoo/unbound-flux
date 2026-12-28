# Flux Plugin API

Flux plugins are server-side utilities and extensions. They are not Starbound content mods and clients do not need `.plugin` files.

Typical uses include commands, roles, permissions, economy/currency, waypoints, moderation, integrations, audit tooling, and custom server-controlled behavior.

## Lua VM policy

Plugins do **not** have a second Lua backend configuration. They use the same selected VM as gameplay/mod Lua:

```toml
[lua]
backend = "auto"
dialect = "vanilla"
```

The VM implementation is shared by policy; the API and Lua states are not. Plugins receive `flux.*` and plugin-owned state, never gameplay globals such as `root`, `world`, or `player` merely because the same VM executes both domains.

Plugin execution controls remain in `[plugins]` (enabled, timeout, network permission, etc.) because those are Plugin API permissions/resources, not VM selection.

## Capability rule

Plugin API grows in parallel with the authoritative core. When Flux gains a safe generic engine capability, expose it through a permissioned service where useful.

Examples:

- entity spawn/query/despawn/message;
- inventory transaction/give/take;
- teleport/warp;
- player/session query;
- world properties/weather;
- status/effect operations;
- persistent plugin-owned records.

Do not add product concepts such as `TraderNPC` or `BankNPC`. A plugin composes a trader from generic entity, interaction, inventory, storage, and event capabilities.

## Safety boundary

Plugins must not receive raw packet buffers, `&mut World`, mutable entity arenas, storage internals, or engine pointers. Mutations go through actor-safe services and semantic events.

Events use the simple categories already established by Flux:

- notify — observe only;
- transform — modify a structured request/result;
- cancellable — allow/deny a carefully selected operation.

Fired today: `server.starting`, `server.ready`, `server.stopping`, `session.authenticated`,
`session.disconnected`, `world.client.joined`. The other names in `src/plugin/events.rs`
are reserved and not sent yet (plan: `docs/architecture/FUTURE.md` 11).

A plugin's own files are in `plugins/data/<name>/`; `.plugin` bundles are unpacked into
`plugins/.unpacked/`.

Synchronous hooks remain bounded by `[plugins].maximum_hook_millis`.
