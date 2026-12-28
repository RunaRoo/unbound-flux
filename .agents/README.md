# For AI agents (and people)

Read this, [DECISIONS.md](DECISIONS.md) and [ROADMAP.md](ROADMAP.md) before you change code.

## Rules

- What a client, script or mod can see is 1:1 with Starbound 1.4.4 (protocol 747).
  The inside may differ. See [docs/PRINCIPLES.md](../docs/PRINCIPLES.md).
- Data decides: no code for single items, monsters, worlds or mods.
- Pure Rust in the default build.
- One place for one concern. Look for the existing module before you write a new one.
- The client owns the player's inventory, techs and quests. Do not move that to the
  server to hide a protocol error.
- Something that is missing fails with a clear message. No invented results.
- Never test with a real `storage` folder. Use a copy.
- Never add game files, Starbound source code or other people's mods.

## Work

1. One topic, up to 500 changed lines (1000 at most).
2. `cargo build --release` and `cargo test` must pass.
3. "Done" needs proof: name the test or what was seen in the game. Compiling is no proof.
4. Say plainly what was not tested.
5. A choice that others could undo by accident gets a line in `DECISIONS.md`. What
   players notice gets a line in `CHANGELOG.md`.
