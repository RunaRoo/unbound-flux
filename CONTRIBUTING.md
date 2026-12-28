# Contributing

Flux is a hobby project of one person. Reviews can take weeks, and not every change will be
accepted. Please do not take it personally.

## Before you start

- A bug: open an issue with the output of `version`, what you did and what happened.
- Something big or a new feature: open an issue first and wait for an answer. That saves
  you work that may not fit.

## Rules for a pull request

1. **Up to 500 changed lines, 1000 at most.** Every line is read by one person.
   `tests`, `vendor` and `Cargo.lock` do not count. Split bigger work into steps
   that each make sense alone.
2. **One topic.** No reformatting or renaming next to a fix.
3. **It compiles and the tests pass**, without extra steps:

   ```sh
   cargo build --release
   cargo test
   ```

4. **Say how you tested it.** If players can notice the change, try it with the real game.
5. **Behaviour follows the original server.** See [docs/PRINCIPLES.md](docs/PRINCIPLES.md).
   No special cases for single items, monsters or mods: read it from the assets.
6. **No C or C++ in the default build**, and new dependencies only with a good reason.
7. **AI tools are allowed.** You must have read, understood and tested what you send.
   Rules for the agents are in [.agents/README.md](.agents/README.md).

## Never send

- Game files, parts of `packed.pak`, or files of other people's mods
- Source code of Starbound, or code copied from it
- Code whose license does not allow it to be used here
- Worlds, characters, logs or settings with private data

## License of your contribution

You keep the copyright of what you write. By sending it you

- confirm that you have the right to do so,
- put it under the [Mozilla Public License 2.0](LICENSE.txt), and
- allow the project owner to also release it under other licenses later.

The last point exists so that the license can be changed one day without asking every
contributor. Versions that were already published keep their license.
