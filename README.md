<img src="assets/branding/FluxIconRounded.png" width="128" alt="Unbound: Flux logo">

# Unbound: Flux

**Starbound server in Rust**

Flux is a dedicated multiplayer server for Starbound 1.4.4. It replaces the server that comes with
the game: players join with the normal game, and mods (`.pak`) can be used. On the outside it
aims to behave exactly like the original server, on the inside it is a different engine,
called Lunatic Engine. It runs on Windows, Linux and macOS (Apple Silicon).

**This is an alpha version and a hobby project of one person.** The story after the first
chapter, colonies and long games with many players are not fully tested. Make backups of
your `storage` folder, and read the [known issues](#known-issues).

Flux is written with much help from AI tools (Claude and ChatGPT) and checked with
automatic tests and by comparing it with the original server.

## Run it

You need your own copy of Starbound. Flux contains no game files.

1. Download the zip for your system from the releases page, or build it (below).
2. Copy `packed.pak` from `steamapps/common/Starbound/assets` into the `assets` folder.
3. Start Flux.
4. In Starbound, open Options and turn on **Allow Assets Mismatch**.
5. For a new character, tick **Skip intro mission**: the intro is not finished yet.
6. Join Game, address of the server, port 21025.

Settings are in `config/flux.toml`, `help` in the console lists the commands.
Server mods (`.pak`) go into `mods`.

| Download | State |
|---|---|
| `flux-<version>-windows-x64`, `windows-x32`, `linux-x64` | started and tested |
| `flux-<version>-linux-x32`, `linux-arm64` | compiled only, please report if it works |
| macOS on Apple Silicon (arm64) | compiled and worked, no download yet: build it yourself (below) |
| `flux-<version>-endeavour-java` | a "what if" build for Java 11+, can be slow, see [jvm](jvm/README.md) |

## Known issues

- **The intro mission is not finished yet.** It cannot be completed: the Matter Manipulator cannot
  be picked up. Tick **Skip intro mission** when you create a character.
- **Players need the same mods as the server.** **Allow Assets Mismatch** does not add missing mods,
  and the game can stop with an error.
- **The game and Flux calculate different checksums for the same assets.** So the game refuses
  to join until **Allow Assets Mismatch** is on in its options. It stays on after that.

## Build it

Install Rust from <https://rustup.rs>, then:

```sh
cargo build --release
```

The program is `target/release/unbound-flux`. No C or C++ library is compiled; on Windows,
Rust itself needs the Visual Studio C++ build tools for linking. More in [docs/BUILDING.md](docs/BUILDING.md).

## What is where

| Folder | Content |
|---|---|
| `src` | the server |
| `vendor` | luars, the Lua interpreter, with fixes (MIT) |
| `tests` | test data, and `tests/lua`: a mod that tries the Lua API |
| `experimental` | plugins. **The plugin API is still raw and will be extended greatly** |
| `scripts` | makes releases, checks dependencies |
| `jvm` | the Java build |
| `docs` | building, principles, plugin API |
| `.agents` | rules and decisions, for AI agents and for people |

## Help

Bug reports are welcome: add the line that `version` prints in the console.
Read [CONTRIBUTING.md](CONTRIBUTING.md) before you send code.

## License

Copyright (c) 2026 Friderika Coulson (NanoBee) and contributors, see [NOTICE.txt](NOTICE.txt).

[Mozilla Public License 2.0](LICENSE.txt). You may use, change and share Flux; changed Flux
files stay under the same license when you share them. `vendor/luars-0.26.2` and the example
plugins are MIT.

Not an official Starbound product. Not made by or connected with Chucklefish.
Starbound is a trademark of its owner.
