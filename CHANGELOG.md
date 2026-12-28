# Changelog

## 0.38.2 (2026-12-26) — smaller worlds on disk, fewer writes

- Stored worlds take about a quarter of the space (25.7 to 5.9 MB in a real server
  folder). The large JSON files of a world (`Objects`, `Containers`, `Generation` and
  others) and the star map are compressed now: `Objects.json.z`. JSON under 4 KB
  stays a normal text file.
- `world_compress` is `default` (level 6) for new configs, it was `fast`. It covers all
  of these files. Set it yourself in an existing `flux.toml`, which keeps its value.
- `storage compact` in the console compresses the worlds of older versions at once.
  Players can stay. Without it a file shrinks when it is next saved.
- **0.38.1 and older cannot read worlds saved by this version.** Keep a copy of
  `storage` if you may want to go back.
- Compression runs on the storage thread, not in the tick of a world.
- Fewer disk writes: the universe clock was saved every 10 seconds, by a world's own
  tick; it is saved with everything else now (`checkpoint_seconds`). Chests are no longer
  saved every minute when only their ageing timer moved.
- Trigger zones in dungeons and missions have the size drawn on the map. They were always
  10 x 10 blocks, so the ceremony of the intro did not start when a player walked in.
- A server killed in the middle of saving a world's JSON lost that file (its chests or
  objects); the new version or the backup is used now.

## 0.38.1 (2026-12-25) — first release

- `config/flux.toml` for new servers shows what admins change; all other settings are
  there with their defaults, switched off by a `#`. Settings without any effect are gone
  (`[server]`, `[tutorial]`, `w0_*`, `w1_*`, `shared_ai`, `strict_handshake` and others).
  Files of earlier versions still load.
- Fewer folders: no `cache`, `temp`, `integrations`, `native` (with `sbinit.config`,
  which only Vanilla reads) and `plugin`. What plugins save is in
  `plugins/data/<name>`, it was in `plugin/<name>`: move it if you have any.
- `logs/lua-errors.txt`: problems in scripts of mods and plugins, each one once.
- Large planets tick about three times faster (127,000 entities, 150 mods: 3.7 to
  1.2 ms), and the hitch on arrival fell from 580 to 73 ms. Object scripts, wires,
  damage, animations and the scripts' entity table now deal with the objects of loaded
  sectors only, like Vanilla, instead of all of the planet.
- Reports are for developers now: the files in `reports/`, `/inspect`, `/worldmap`,
  `/selftest` and `memory dump` exist only with `cargo build --features debug`. TPS, tick
  times, `metrics`, `sysreport`, `worldstats` and `/memory inspect` stay in every build.
- `version` (console and chat) and `--version` tell the exact build:
  `0.38.1+<commit>`, `.modified` for changes that were not committed. Also in
  the log's first line, crash reports and the exe's properties. The client names its
  commit in `--build-info` and crash reports.
- The Java build is called Endeavour. It has no memory limit of its own up to 4 GB; use
  Java's `-Xmx`.
- Items can be taken out of a fridge or chest again when another inventory tab
  is full. Flux mixed up the tabs: it checked the wrong one for room.
- Unbound client: colors are those of the original client. Tints, shadows and
  everything half transparent were too bright, most of all the background at night.
- Unbound client: enhanced light, switched with F6 (`lighting.*` in magma.config).
  Lamps light the world per pixel with soft shadows, light beams are visible in
  the air, daylight falls into caves and rooms, very bright places glow.
- Unbound client: footsteps, opening chests, fades and highlights no longer run
  faster on a screen with more than 60 pictures a second.
- Unbound client: `--continue` goes straight on with the last character.
- Worlds with many stored sectors tick faster: every camera movement of a player
  listed the world's whole folder.
- A chest's fixed contents are one stack per entry, as on Vanilla.
- Experimental: Flux as a Java program, without native code (`jvm/README.md`).
- Flux needs far less memory with many mods: about 1.4 GB instead of 7 GB
  after loading a set of 100+ mods (Vanilla about 3.2 GB). Every finished
  script left its code in memory, and all behavior trees of all mods were kept
  ready; now they are built when a creature needs them. Loading is faster.
- Food that ages no longer causes a small hitch every ten seconds.
- Multiplayer: entering a world where another player had changed the held item
  no longer throws you out. You see players, their projectiles and mechs as
  they are now, not as they were when they arrived.
- The star map of an old Vanilla game stays too: with Vanilla's
  `universe.chunks` in the storage folder its systems keep their planets, also
  when other mods would generate them differently now. Without it the client
  dropped out ("Key '6' not found in Map::get()") on a planet the new map lacks.
- The Unbound client opens no console window; start it with `--console` to see
  one. Its log is always in `magma.log` beside `starbound.log`. The option
  `appear_cli` is gone. A failed start shows a message box.
- Worlds with many creatures run evenly. All creatures of an area ran their
  scripts within the same tick, every tenth one; now they take turns. A
  creature a mod spawns no longer reads its animation file twice, script
  memory is cleaned up in smaller steps, and projectile files are read at the
  start instead of at the first shot. A planet with 100+ mods: 2 late ticks
  instead of 55, both while arriving.
- The server console keeps what you type: log lines appear above the input
  line. It has a history (Up/Down), completes commands with Tab and shows
  shorter lines; the log file still has everything.
- The Unbound client needs 1.4 GB less with many mods: it no longer loads the
  behavior trees only a server runs.
- Projectile files without an image or with a wrong value are refused, like on
  Vanilla; its clients do not know them either.
- NPCs that walk along a path move their legs again.
- Teleporter bookmarks and visited systems of an old Vanilla game stay: with
  Vanilla's `universe.dat` in the storage folder Flux continues that universe
  (its id, flags and time).
- Picking up an item no longer fails when Flux thinks the inventory is full;
  the client decides, like on Vanilla.
- Wired machines in containers, food ageing scripts, monsters without mass and
  numbers like `0.` in mod files work like on Vanilla. A broken mod file no
  longer stops the start.
- Worlds from an earlier Vanilla game come along: put its `.world` files into
  `storage/universe`. On the first visit Flux takes tiles, objects, chests,
  plants and creatures from the file. A planet that is different with the
  mods installed now is created anew, with a warning in the log.
- A character wearing an item of a missing mod is a full player: monsters and
  damage ignored such a player before.
- The intro mission keeps its background and level parts: large objects stay
  visible while any part of them is on the screen.
- OpenStarbound players are full players on Flux. Their client keeps binary
  keys in its animation data, which Flux refused as invalid text: they could
  play, but monsters, damage and ship pets did not know them. The bot now also
  plays as an OpenStarbound client: login and 15 scenarios match Vanilla.
- Frackin' Universe runs on Flux. The same scenarios were played by a bot on
  Vanilla and on Flux: intro, ship choice (vanilla ship and build-your-own),
  the first two story chapters, story missions, planets and admin commands.
  What changed on Flux:
  - Finding a new player's starter world takes a moment instead of half a
    minute, and Flux no longer uses more and more memory on big planets.
  - Build-your-own ships get their teleporter, doors, lights and engines.
    A dungeon placed by a script clears the objects in its way.
  - Objects placed by a script are ready at once: S.A.I.L. wakes up.
  - Big planets no longer freeze for seconds when chests and objects are
    saved, and a slow world still answers its players: terrain keeps
    arriving. A planet's far dungeons go to sleep after about ten seconds
    also when the server is behind.
  - Liquid at the bottom edge of a world no longer stops that world.
  - Scripts can find and message a player by unique id, search areas wider
    than half the world, and use negative update intervals.
  - Images with a transparent key colour are read as transparent.
- Mod and game scripts now get the same answers as on Vanilla. The same
  script ran on both servers and about 16,000 answers were compared. What
  changed on Flux:
  - Functions take and refuse the same argument types as Vanilla, and error
    messages name the function.
  - Each kind of script sees the functions Vanilla gives it; extras are gone.
  - Text used as a number, whole numbers written as "1.0", `math.modf`,
    `string.gsub` and null values in tables follow Vanilla.
  - New monsters and NPCs start facing left, NPCs turn towards what they aim
    a tool or torch at, and force regions for monsters reach them.
  - Animated objects facing left are mirrored in script positions.
  - Item prices count the whole stack.
  - A status effect that is removed or blocked now runs its ending script,
    not only one that runs out. Being cured of melting still leaves a burn.
- Flux can run inside the Magma client as its single player server. The
  client talks to it in memory, without a network socket. Pausing stops the
  worlds, leaving to the title saves them, and others can join only when
  the player allows it.
- Unloaded worlds no longer count as running in the performance numbers.
- Hits on a monster or NPC at 0 health (a boss in its death scene) now
  report a kill to the attacker, as on Vanilla; Flux reported nothing.
- Your ship now travels with your character, as on Vanilla. A character
  whose ship was built on another server (Vanilla or Flux) arrives with
  that ship, and what you build on your ship on Flux is saved into your
  character's ship file, so it loads on any server. A character without a
  ship file gets a new ship. Ships made on Flux before this update stay as
  they are.
- Players now see "Player 'X' connected" and "Player 'X' disconnected" in
  chat, as on Vanilla.
- Refused admin commands use Vanilla's wording (for example "Insufficient
  privileges to spawn stagehands.").
- Parties checked against Vanilla: invite, accept, beam to a party member,
  and a shared team mission.
- Visiting another player's ship checked against Vanilla with two bots at
  once; players see each other walk smoothly.
- Death and respawn checked against Vanilla (new bot scenario `death`):
  dying on your own ship, in a mission, after a mission checkpoint, and
  quitting while dead all behave the same as on Vanilla.
- The server now knows who sits in a vehicle. The seat index was
  decoded and written as a signed VLQ, but Vanilla's `VlqS` is
  unsigned, stored as index + 1 with 0 meaning "none", so seat 0 was
  lost. This affected:
  - a client player's seat, so `vehicle.entityLoungingIn` and
    `world.loungeableOccupied` missed riders;
  - the seat Flux sends for NPCs and monsters;
  - the moving-collision surface id.
- Vehicle seats count as lounge anchors, like Vanilla's
  `Vehicle::loungeAnchor`. NPCs can sit in them, and
  `world.loungeableOccupied` answers for vehicles, including the
  client-owned mech.
- Rails checked against Vanilla: the hylotlmission1 lift (wall button,
  rail stop, composite rail platform) waits and rides the same way on
  both servers. New bot scenario `rails`.
- The modular mech is now a full slave entity on the server, as in
  Vanilla. Flux reads the mech's whole net state (damage team, seats,
  force-region and collision flags), so other players' attacks and
  master-only damage can hit it (its replicated collision poly). Its item
  magnet pulls dropped items, and server scripts see it.
- An animator tag set on a part the animation does not define is now
  ignored, like Vanilla. It used to fail, which stopped the server from
  building the deployed mech.
- Vehicle controllers work: a hoverbike deployed from its controller item
  now appears. Flux rejected the vehicle the client sends because it read
  its movement state as an actor's. Deploying, storing, mounting and
  driving now match Vanilla.
- Vehicles now have solid moving collisions, as in Vanilla. Monsters,
  NPCs and item drops collide with a vehicle's `physicsCollisions`
  (following its animated parts, with category filters). They stand on
  it and ride along when it moves. Clients see the ridden surface in the
  movement net state. Vehicle force regions now push other entities.
- Dungeon layouts match Vanilla for the same seed (all space stations,
  ancient vaults, penguinship). Two fixes in dungeon parts:
  - connectors are tried in the order Vanilla's part reader visits them
    (tile layers row by row, then object groups; rectangles column by
    column), not sorted by position;
  - when map layers are merged, a cell stays occupied if any one layer
    occupies it. An `allowOverdrawing` rule in one layer no longer frees
    a brush from another layer.
- A floating dungeon without a player start spawns the player at
  (0, height / 2), like Vanilla (was the world centre).
- Liquids wake up when a sector loads, like Vanilla. Dungeon pools now
  settle even where no player is looking (bountylair1 swamp water).
- Worm caves start where Vanilla's do. Vanilla's build evaluates
  `Vec2F(randf(), randf())` right to left, so the y offset is drawn
  first. The same order is now used for the random world search and
  for system object spawn positions.
- Dungeon map cells that are empty in the back layer clear both layers,
  liquid and mods, like Vanilla's empty back tile (was background only).
- Terrain blending around a dungeon uses Vanilla's inclusive dungeon
  bounds (one tile smaller).
- A dungeon cell keeps only the last material written to it, real or
  biome, so grass no longer grows where Vanilla has none.
- Cyberspace, bountylair1 and apexmission1 now match Vanilla tile for
  tile.
- Vehicles: the server now runs Vanilla vehicles (cars, hoverbikes, boats,
  the mech). They spawn from dungeons, scripts (`world.spawnVehicle`), the
  vehicle controller item and the new admin command `/spawnvehicle <name>
  [parameters]`; they save with the world, run their scripts, take driver
  controls, and you can sit in them. Client-owned vehicles (the mech) are
  visible to server scripts.
- Polygons read from asset JSON (collision, force and status areas,
  animator part polygons) are now turned counter-clockwise like Vanilla's
  `fixInsideOutPoly`.
- Sorting follows Vanilla's `std::sort` (as the MSVC build does it) where
  the order of equal items matters: collision polygons at the same
  distance, biome item priorities and dungeon plant brushes. Monsters
  spawned inside terrain now stay stuck as in Vanilla instead of popping
  out, which removes the extra coordinator stagehand in bountylair3.
- Floating dungeons (missions, ships, stations) match Vanilla's biome
  dressing: brushes place biome items left to right, grass and other
  ephemeral plants no longer block objects, and grass is laid after the
  dungeon's plants (penguinmission2 ice shards, glitchmission1 grass).
- The player start on planet-type instance worlds is random each time a
  world is created, as in Vanilla, rather than fixed by the world seed.
- Messages between objects are answered within the call, as in Vanilla:
  station expansion slots no longer fail (`stationgrid.lua:129`).
- Object scripts all run `init` before any of them updates, as when
  Vanilla adds entities to a world.
- A reply to a client's message no longer reaches the client after it
  has moved to another world; the Vanilla client would abort with
  "EntityMessageResponse received for unknown context".
- Vehicle damage: vehicles can be shot and wrecked as in Vanilla (their
  script takes the damage; the hoverbike explodes at 0 health), and their
  own damage areas hurt others. Hoverbikes no longer fail to start their
  script (`vehicle.setPersistent` now accepts nil and strings like
  Vanilla). New `vehicle-damage` bot scenario matches Vanilla.
- Ship travel checked against Vanilla (new `ship-travel` bot scenario:
  ship upgrades to levels 2 and 4, two in-system flights, beam down,
  beam up, reconnect): same as Vanilla.
- Beaming down to a planet no longer disconnects the player. The new
  World now loads before the warp completes, instead of blocking the
  connection's writer (whose queue overflowed during a long first load).
- Planets where no "safe" spawn was found failed to generate. The player
  start search now follows Vanilla's `findPlayerStart` and always returns a
  position.
- Big planets with many dungeons failed to save their generation manifest
  (8 MiB cap); the cap is now 64 MiB.
- Vanilla loaded area (`engine.vanilla_loaded_area`, on by default). A
  World keeps only some sectors (32x32 tiles) loaded, each for 9-11 s
  (worldstorage.config `sectorTimeToLive`), renewed by:
  - every player's view padded by worldserver.config
    `playerActiveRegionPad`;
  - keep-alive entities (players, waypoint stagehands, story NPCs);
  - wire networks, which load and expire together (WireProcessor);
  - falling-block checks after tile and door changes, so corridors where
    NPCs keep using doors stay loaded;
  - the player start area, and `world.loadRegion`.

  Entities outside the loaded area do not update, and scripts no longer
  see them: `world.entityQuery` and the related queries, `entityExists`,
  messages. Loaded non-persistent entities that leave the area are
  removed without dying, so they leave no drops. `world.regionActive` and
  `world.loadRegion` now answer like Vanilla. The ship's loaded area
  matches Vanilla's sector for sector (`loaded-area` bot scenario).
  Set the option to false for the old radius rules
  (`active_entity_radius`).
- Persistent NPCs, monsters and stagehands outside the loaded area are
  stored with their sector like Vanilla (WorldStorage entity sectors):
  their script `uninit` runs, clients see them leave without dying, and
  when the sector loads again they come back with a new id and run
  `init` again (with their saved script storage). Entities with a
  unique id stay resident for now, so `world.loadUniqueEntity`, unique-id
  messages and quests keep finding them at once.
- Projectiles leaving the loaded area are removed like Vanilla: `uninit`
  runs, no death actions, no explosion.
- A World's first load activates every sector its template dungeons
  touch (WorldServer::init places them with m_generatingDungeon), and
  `world.placeDungeon` loads the sectors it writes.
- Every scripted entity runs `init` before any entity updates in a step,
  so a script can no longer reach an entity whose `init` has not run
  (an NPC calling an entity re-created this step failed with "does not
  exist or is not a local master scripted entity").
- `world.entityName` returns the type name of Stagehands and Projectiles.
- `world.callScriptedEntity` passes tables between scripts of one World
  directly, like Vanilla; they are not copied.
- Plain chat follows its send mode like Vanilla: Broadcast reaches
  everyone, Local only the players on the sender's World, Party the
  sender's team (Local without a team). Messages carry the sender's
  connection, so the client puts the chat bubble over the right Player,
  and the text is sent as typed.
- Containers with a platform or solid top (fridges, crates, ...) can be
  stood on again: their collision tiles were never placed, unlike other
  objects. Objects and containers now share one tile routine.
- The bounty ship encounter (and other floating dungeons whose start point
  lies left of x=0) can be entered: Flux refused the start point, Vanilla
  wraps it around the world.
- Bot tests: `mods/flux_fixedseeds` gives the 31 randomly seeded instance
  worlds a fixed seed so their layouts can be compared with Vanilla.
- Monsters in bounty lairs (and any script using `object:method()` through
  an `__index` function) work again: a bug in the Lua engine sometimes
  gave scripts the wrong value when the call grew the Lua stack, so the
  lair's beam monsters spawned about 1000 group coordinators a minute.
  The fixed engine copy is in `vendor/luars-0.26.2`.
- Scripts may pass any value where Vanilla takes true/false (nil is
  false, other values true), so secret doors in the ancient vaults work.
- A damage script that returns nothing useful no longer stops the World
  and disconnects its players; the error is logged, as in Vanilla.
- Bot tests: `instances-tour-a`/`-b` (40 instance worlds) and
  `bountylair3` scenarios.
- Story mission surfaces look like Vanilla: their biome uses Vanilla's
  biome seed (plants, bushes and seed objects were others), dungeon dirt
  gets its grass, and plants grow next to objects as they do in Vanilla
  (only an object's solid spaces and rooting anchors keep plants out, on
  planets too).
- All story missions can be entered: Flux now reads 16-bit and
  1/2/4-bit PNG images like Vanilla (hylotl mission buttons, the tentacle
  mission's dungeon maps and about 350 other images failed before), and a
  temporary mission World can no longer be deleted while it is still being
  created. Bot tests: new `missions-tour` scenario.
- A login with the UUID of a connected Player replaces that Player when
  the login may be administrator (Vanilla: "Duplicate Uuid joined and is
  Administrator so has priority."); other logins still get "Duplicate
  player UUID".
- `/ban` also accepts Vanilla's form `/ban <user> <reason> <ip|uuid|both>
  [seconds]`, with Vanilla's replies; Flux's `/ban <player> [reason]`
  works as before.
- Bot tests: chat events record the channel and sender connection;
  compare.py leaves out the ship tech stations' random reboot reminders;
  new `chat-modes` scenario.
- Bot tests: `run.ps1 -CpuThreads N` pins the servers and the bot to N
  hardware threads at Idle priority, for a quiet machine.
- Dungeon wires are connected (Vanilla DungeonGeneratorWorld::
  connectWireGroup). Flux collected every dungeon's wire groups but never
  connected them, so switches, pressure plates, sensors and the doors,
  traps and lights they drive were unwired in every dungeon. They are now
  connected once when a World first loads, before any Object script
  initializes (existing Worlds get them on their next load), and right
  away for dungeons placed at runtime (`world.placeDungeon`).
- Material, tile mod and liquid names keep the asset's spelling
  (`world.material` returned `metamaterial:lockeddoor` for Vanilla's
  `metamaterial:lockedDoor`); lookups stay case-insensitive.
- Vanilla admin commands: `/timewarp`, `/setdungeonid`, `/setspawnpoint`,
  `/spawntreasure`, `/spawnmonster`, `/spawnnpc`, `/clearstagehand`,
  `/kick`, `/unbanip`, `/unbanuuid`, and a bare `/list` in Vanilla's
  `$cid : nick : $$uuid` form (Flux's `/list players`, `/ban`, `/freeze`
  and `/pardon` are unchanged; unban works on the Flux ban store). Same
  arguments and replies as Vanilla.
- The server now knows where a player aims (Player aim position from its
  network state). Commands that act "at the aim" in Vanilla use it,
  including `/spawnitem`, `/spawnstagehand`, `/spawnliquid` and
  `/placedungeon`, which used the player's position before.
- Stagehands have Vanilla's bound box (`broadcastArea`, else 10x10) for
  queries.
- Connection ids follow Vanilla (`IdMap::nextId`): the first player is 1
  again. Flux gave an id to every TCP connection, including port probes
  and failed handshakes, which shifted ids (`/list`, `/kick $1`) and
  the players' entity id ranges.
- `/setdungeonid` and `/settileprotection` with an unparsable argument
  give no reply, like Vanilla (its reply throws).
- Bot tests: an `aim` step and the `admin-commands` scenario (same
  replies on both servers).
- Celestial chunks are about 6x faster to produce (starter world search,
  navigation, warp targets). Like Vanilla's
  `generateTerrestrialWorldParameters`, a planet's parameters are now
  chosen without building its whole layout (terrain, cave and ore
  selectors, biomes, region cells); the layout is built only when the
  World is created. Output is byte-identical (24 chunks, 29 MB compared).
  The erchius bot scenario dropped from 214 to 51 server CPU seconds
  (Vanilla: 33); the starter world search alone took ~180.
- Celestial chunks leave memory 10 s after their last use, like Vanilla's
  chunk cache (they load back from `universe/`). Peak server memory in the
  erchius bot run: 3.1 GB -> 2.2 GB.
- The damage manager skips smashable Objects that no damage source can
  reach (same hits; it built every smashable's hit shape every tick).
- Bot tests: tile differences show the exact tiles and their materials,
  and compare.py prints each server's CPU time and memory
  (`server-stats.json`). New scenarios `erchius-state` (story3 up to the
  erchius mission) and `idle-ship`; `thread-cpu.ps1` samples per-thread CPU.
- Plants are found by script entity queries (`world.entityQuery` and the
  like): they had no position in the scripts' entity table. Position is the
  tile position and the bound box is Vanilla's Plant::calcBoundBox.
- `world.entityTypeName` returns the Object name for every container
  Object (chests, lockers); it was nil unless the container had a script.
- Removed generated Objects stay removed. Flux replays a World's
  Generation.json on every load to create its Objects, so any generated
  Object or Container that was gone came back: the upgraded ship got its
  Tier0 locker, teleporter and broken light back and every light twice
  after the next load, and a broken dungeon Object would have returned the
  same way. Object and Container stores now keep the name and position of
  removed generated ones (`removedGenerated`) and skip them on load.
- `/spawnstagehand <type> [json]` (Vanilla admin command). Flux spawns at
  the player's position; Vanilla uses the aim position.
- Bot tests compare server-side state: the `stateDump` scenario step
  spawns a test-only stagehand (`flux_statedump`, loaded by
  both servers) that logs the entities and tile chunk hashes its scripts
  see, and compare.py diffs the two servers per label. story3 dumps at the
  outpost, the erchius mission, the hunting caverns, the artifact altar and
  the upgraded ship; `ship-state` is a 30 s smoke scenario. Entities are
  dumped only inside the area Vanilla keeps loaded around the bot
  (±90 × ±48 tiles).

- Bot scenario `story3` (Visit The Outpost with scan mode, the Floran
  clues, the Ceremonial Hunting Caverns, Ixodoom, Nuru and the Floran
  artifact) plays on Flux. Fixed on the way:
  - Dungeon Objects can anchor on another Object's platform or solid
    collision, as on Vanilla where placed Objects fill their collision
    spaces with the objectplatform/objectsolid meta materials. The
    Outpost's Beakeasy bar top (a scan target of Visit The Outpost),
    two filing cabinets, a crate and a roof vent were missing.
  - New Vanilla admin command `/spawnitem <item> [count] [parameters]
    [level] [seed]`. The drop lands at the player's position (Flux does
    not decode the aim cursor yet).
  - Objects of a World loaded from disk are back in scripts' spatial
    queries (`world.entityQuery`, `objectQuery`, behavior `findObject`) and
    keep their lounge and status-effect areas. The load path rebuilt their
    tiles but not their gameplay position, so 1243 of 1285 Objects in the
    Ceremonial Hunting Caverns were invisible to scripts. Ixodoom's death
    then never found the dirt trapdoors to open, and Nuru never reached
    the artifact altar.
  - keepAlive NPCs and stagehands update while no player is near, as their
    sector stays loaded in Vanilla (WorldGenerator::entityKeepAlive). Nuru
    (`keepAlive`) froze on her way to the artifact altar once the player
    went ahead. Spawner monsters keep the distance culling.
  - `world.platformerPathStart` (incremental PlatformerAStar PathFinder
    with `explore` / `result`, as `scripts/pathing.lua` uses it). The ship
    pet no longer dies of a script error every few seconds.
  - `world.entityQuery` with `callScript` (behavior `broadcastNotification`)
    now calls the script on every broad-phase candidate like Vanilla's
    World::query selector: entities whose metaBoundBox meets the query's
    bounding rect, even if the exact bound test then drops them. Ixodoom
    (metaBoundBox ±15) never heard Nuru's "startboss" and stayed in its
    cocoon. Monsters now carry their variant metaBoundBox and NPCs
    Vanilla's fixed ±4 box for this.
  - A client view window larger than the sector cache no longer drops
    the connection ("sector disappeared from actor-owned cache"), and the
    tile updates for a large window go out bundled like Vanilla's
    TcpPacketSocket instead of filling the writer queue.
- Bot scenario `story2` (Become Space-worthy: Penguin Pete, the Erchius
  Mining Facility, crystals, ship upgrade to level 3) gives the same result
  on Vanilla and Flux, ship upgrades, money and items included. Fixed on
  the way:
- Idle planets and client ships now stop like Vanilla's
  shutdownInactiveWorlds (Flux stopped only instance worlds). A ship
  upgrade bought away from the ship is applied when the ship next loads,
  as in Vanilla. A World is stopped when two housekeeping passes in a row
  (30 s apart) found it without players, so a warp in progress is safe.
- Outpost villagers died of script errors:
  - `world.spawnStagehand` now runs the stagehand's `init` before
    returning (like spawnMonster; Vanilla addEntity), so a group's new
    coordinator can be called at once.
  - `world.callScriptedEntity` on an Object without scripts, or on a
    script in its error state, returns nil like Vanilla's
    LuaBaseComponent::invoke instead of raising (villagers ask every
    nearby Object `npcToy.isAvailable`).
  - While a player is on the World, scripted Objects outside the active
    area run `init` (not `update`), so the Objects NPC queries return are
    initialized as in Vanilla's loaded sectors. With no player there,
    nothing inits early, so SAIL still greets the arriving player.
- Script calls are re-entrant like Vanilla: a script called by another
  may call back into its caller (SAIL's tech station spawns the pet, the
  pet calls the station's `setPet`).
- An error inside a script called with `world.callScriptedEntity` is now
  logged ("Exception while invoking lua function ...") like Vanilla.
- A new player's ship is created at login even when they spawn in the
  intro (Vanilla clientConnect -> clientFlyShip), so the client context
  carries the T0 ship's upgrades (crewSize 2) from the start.
- Creating a world no longer fails when Windows briefly denies the final
  directory rename (virus scanner or indexer holding a handle): the rename
  is retried for up to 3 s. A new player's intro instance failed this way
  once under load ("Access is denied", login refused).
- A player state update sent just before a warp no longer raises
  FLUX-PROTO-0001 while the server is moving the player between worlds.

- Bot scenario `story1` (wake SAIL, Getting Started, beam down, repair the
  ancient gate, Outpost, Esther, quest handed in) now gives the same result
  on Vanilla and Flux. Fixed on the way:
- Booting SAIL disconnected the player: the ship upgrade queues one
  TileUpdate per changed tile (as Vanilla does), which went over Flux's own
  2048-packet client queue limit. The count limit is now 65536; the 16 MiB
  byte limit stays. The "central structure Object could not be placed"
  warning for the old ship's residual SAIL console and door is now debug
  (Vanilla skips them silently).
- SAIL answered every click with the AI screen during its wake-up dialog:
  an `onInteraction` that returns nil now means "no action" like Vanilla's
  Object::interact, not the config interactAction.
- The starter world had no ancient gate: terrestrial layer dungeons place
  with blendWithTerrain (DungeonGenerator markSurfaceAndTerrain), so their
  air/ground rules compare against the layer height, not the not yet
  blended terrain. gardengate failed every try on hilly ground.
- Esther could not be found from the Outpost arrival point: scripted
  entities now run `init` when added, even where nothing is simulated
  (WorldServer::addEntity), so `npc.setUniqueId` in bmain `init` makes
  her findable at once. `update` still waits for the entity to be active.
- A player arriving on a world replayed an object's last speech bubble (SAIL
  repeated "System is down" on every reconnect): the chat event counter is
  now part of the joining client's initial state, as in Vanilla.

- The headless bot plays the whole Protectorate intro (scenario
  `intro`) with the same result on Vanilla and Flux: uniform, ceremony,
  matter manipulator, sword, escape ship, own ship, quest complete,
  introComplete set. Two Flux faults found and fixed on the way:
- Taking an item from a container with the stock client failed ("takeItems
  count must be a non-negative integer"): the client sends NPos for "take
  all", which Star Json stores as -1. Container message slots and counts
  now use Json::toUInt rules (signed cast, float truncated).
- The intro never finished on Flux: `/stagehands/messenger.lua` (every
  dungeon mission area) calls `string.find` with a number pattern, which
  Lua 5.3 accepts and luars refused, so no mission-area message reached the
  quest. The string library now coerces numbers like Lua 5.3 (find, match,
  gmatch, sub, len, lower, upper, reverse, byte, rep; gsub already did).
