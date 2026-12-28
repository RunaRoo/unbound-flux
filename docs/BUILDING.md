# Building Flux

```sh
cargo build --release
cargo test
```

Needs a current stable Rust. The first build downloads the dependencies.

## Features

All of these are optional. The normal build and its tests do not use them.

| Feature | Content |
|---|---|
| `debug` | reports in `reports/`, `/inspect`, `/worldmap`, `/selftest` |
| `runtime-smol` | smol instead of tokio (choose one, with `--no-default-features`) |
| `cpplua`, `superfast-lua` | other Lua interpreters, need a C++ compiler; experimental |
| `overhauledworldgen` | tuning files for the world generator |
| `eula` | the server starts only after the terms in `eula.txt` are accepted |
| `gui` | window for macOS, not maintained |
| `llm-interface`, `128bit`, `spin-api`, `justengine` | unfinished |
| `jvm-dist` | used by [the Java build](../jvm/README.md) |

Without the console window's dashboard:

```sh
cargo build --release --no-default-features --features runtime-tokio,rustlua
```

## Tests with game files

Some tests need your own `packed.pak` and are skipped otherwise:

```sh
FLUX_TEST_ASSETS=/path/to/packed.pak cargo test -- --ignored
```

Four of them also need a ship that the normal game saved: set `FLUX_TEST_SHIPWORLD` to a copy
of a `.shipworld` file from Starbound's `storage/player` folder.

## Releases

`python scripts/release.py [platform ...] [--java]` builds the zips in `releases/<version>`.
It is made for a Windows PC; Linux is linked with [zig](https://ziglang.org).
