# Experimental

## Plugins

**The plugin API is raw.** It works, but it will be extended greatly and will change without
staying compatible. Do not build something big on it yet.

`plugins/Waypoints` and `plugins/WorldTools` are examples (MIT). Copy the folder of one into
the server's `plugins` folder to use it. The API is described in
[docs/PLUGIN_API.md](../docs/PLUGIN_API.md), `scripts/compile-plugin.py` packs a folder into
one `.plugin` file.
