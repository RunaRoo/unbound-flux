# Unbound: Flux — project principles

## The goal

Flux is a Starbound server that is **1:1 compatible with Vanilla**
(Starbound 1.4.4, network protocol 747) and with **OpenStarbound** through a
separate compat layer.

**Outside: the same language. Inside: a different engine.**
Clients, assets, mods and scripts must not be able to tell Flux from the
original server: the wire protocol, packet ordering, Lua API names, argument
conversion, return shapes, error behaviour and gameplay results follow the
original exactly. Under the hood Flux is free to use a completely different
implementation (Lunatic Engine) whenever that gives much higher performance
and stability. A Mazda on the outside, a Lamborghini inside.

Rules that follow from this:

1. **The original is the specification.** When behaviour is unclear, the
   behaviour of the original server decides. Ports cite the
   original function they reproduce.
2. **Different internals are welcome; different observable behaviour is a
   bug.** Caches, indexes, parallelism, batching, native fast paths are fine
   as long as a client, script or mod sees the same result.
3. **No invented defaults.** If something is not implemented, fail explicitly
   (clear error / unsupported callback) instead of returning a plausible fake.
4. **Deliberate deviations are documented** in `CHANGELOG.md` with the reason
   (e.g. safety caps that Vanilla lacks, such as bounded work per tick).
5. **OpenStarbound / xStarbound** live behind a clear boundary: network and
   protocol extensions in `compat/opensb`, Lua dialects in `lua/dialects`.
   Vanilla code paths never depend on them.

## Server only

This repository is the **server** (Unbound: Flux). The client is a separate
project, **Unbound: Magma** (Rust, Vulkan, shaders, ray tracing), and is not
part of this build. Rules:

- No rendering, audio, input, UI or client-prediction code in `src/`.
- What the server needs from client logic is ported as protocol knowledge
  (e.g. "the client re-applies `ClientContext.team` on every update"), not
  as client code.

## The one intentional exception: 128-bit worlds

The `128bit` feature is Flux's own extension: an extended coordinate and
storage format that allows planets and a universe far larger than anything a
player could ever explore. It is **Magma-only** (the Vanilla client cannot use
it) and never changes the Vanilla wire format. Such worlds are always loaded
on demand by region; nothing is ever loaded whole.

## Priorities

Foundation and the Lua runtime first (1:1 with the original), then objects,
NPCs, quests, behaviour trees, and monsters/combat last. Speed, stability and
scalability (1000+ players, one owner per World) are design constraints for
everything.
