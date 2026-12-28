# Lua API probe

A test mod that calls the Lua API with normal, edge and wrong arguments in every kind of
server script, and logs each answer. Run it on two servers and compare the logs.

1. `python tests/lua/build.py` after changes in `cases.txt`.
2. Copy `mod/flux_luaprobe` into the `mods` folder of both servers (test copies!).
3. Join, use `/admin`, warp to a flat world (`/warp InstanceWorld:testarena`) and start it:

       /spawnstagehand luaprobe '{"center":[16,1196]}'

4. Wait about 50 seconds, stop the server, then:

       python -B tests/lua/compare.py original.log flux.log

`expected.txt` lists known differences with the reason. `--summary` only counts.

The project runs this with a bot that is not part of this repository. The steps by hand
above have not been tried as often.
