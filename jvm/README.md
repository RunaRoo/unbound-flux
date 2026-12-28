# Endeavour: Flux as a Java program (experimental)

A "what if" build: it works, but it can be slow. For real servers use the normal build.

    python jvm/build.py                       # target-wasm/unbound-flux.jar, about 8 MB
    java -jar target-wasm/unbound-flux.jar    # in a server folder, like the exe

Rust is compiled to WebAssembly (`wasm32-wasip1-threads`), Endive translates that to
Java class files, and `host/` gives the program files, threads, sockets, time and random
numbers. The jar holds class files only, no native library.

The jar runs on Java 11 or newer (the version Endive is made for; not Java 8).
Building needs a JDK (11 or newer) and `rustup target add wasm32-wasip1-threads`.
`build.py` fetches Endive 1.3.1 once from Maven Central and checks its hashes.

## Parts

| where | what |
|---|---|
| `build.py` | the three steps; options for memory, stack, splitting |
| `host/fluxjvm/Main.java` | start, files, threads |
| `host/fluxjvm/PagedMemory.java` | the program's memory, up to 4 GB; Endive's own ends at 2 GB |
| `host/fluxjvm/Network.java` | TCP for `src/jvmcompat/transport.rs` (module `flux_net`) |
| `host/fluxjvm/Listing.java` | folder listings; Endive's own is quadratic |
| `src/jvmcompat/` | the Rust side: executor, sockets, positioned reads |
| Cargo feature `jvm-dist` | selects it instead of tokio or smol |

Platform differences belong into `src/runtime/` and `src/jvmcompat/`, not into the code
that uses them. Check after changes there:

    python jvm/build.py
    java -jar target-wasm/unbound-flux.jar    # then join with the game

## State, 2026-12-24 (Ryzen 9800X3D, Java 27)

The unmodified Vanilla bot passes `login`, `planet-play` and `platforms`. The server is
ready after about 10 s (stock assets) and uses 2 to 2.7 GB.

Limits:

- About 5 to 12 times slower than the exe in Lua, 2 to 8 times in most other work. Enough for a few players on stock assets; large mod sets were
  not tried.
- Memory: Java's own limit, `java -Xmx6G -jar unbound-flux.jar` (without it Java takes a
  quarter of the PC's memory). Flux itself can use 4 GB of it at most, because WebAssembly
  with files and threads has 32-bit addresses: Rust has no 64-bit WASI target and Endive
  1.3.1 no 64-bit memory (looked up 2026-12-25). The Java program is 64-bit all the same.
  A full heap is reported on the console before the server ends.
- The first login takes about 50 s, because new worlds are written as thousands of
  small files and every path is checked in Java. Later logins are normal.
- A panic ends the server (no unwinding), so a failing world is not isolated.
- `reboot` and Ctrl+C handling are missing; `stop` in the console works.
- Local time is UTC. The last bits of sin, cos, ln and pow differ from the exe, so a planet
  generated here can differ in single tiles.

Java never compiles a method over 8000 bytes, only interprets it: a hundred times
slower. Endive splits most of them; `SMALL` in `build.py` lists crates that need smaller code.
