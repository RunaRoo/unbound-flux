require "/luaprobe/common.lua"

-- The kinds that are spawned once the stagehand's own cases are done.
local function spawnKinds()
  local config = { probe = { list = { 1, 2 }, map = { x = "y" }, int = 1, float = 1.5 } }
  local function spawned(name, ok, id)
    probe.emit("spawn", name, "ok", tostring(ok and id ~= nil and id ~= false) .. (ok and "" or " " .. tostring(id)))
  end
  spawned("object", pcall(world.placeObject, "luaprobeobject", { base[1] - 8, base[2] }, 1, config))
  spawned("monster", pcall(world.spawnMonster, "luaprobemonster", { base[1] - 6, base[2] + 4 }, { level = 3, seed = 5, probe = config.probe }))
  spawned("npc", pcall(world.spawnNpc, { base[1] + 3, base[2] + 3 }, "human", "luaprobenpc", 2, 5, { scriptConfig = config }))
  spawned("projectile", pcall(world.spawnProjectile, "luaprobeprojectile", { base[1], base[2] + 6 }, entity.id(), { 1, 0 }, false, config))
  spawned("vehicle", pcall(world.spawnVehicle, "luaprobevehicle", { base[1] + 8, base[2] + 5 }, config))
end

function init()
  P = config.getParameter("center") or stagehand.position()
  P = { math.floor(P[1]), math.floor(P[2]) }
  local wanted = config.getParameter("sections")
  makeState("stagehand", wanted or { "lua", "json", "sb", "root", "world", "entity", "build", "entities", "behavior" },
    config.getParameter("fuzz") or { "sb", "root", "entity", "stagehand", "config", "behavior" }, 12, function()
      if base then spawnKinds() end
      -- World functions last: wrong arguments may still change the World.
      makeState("stagehand-world", {}, { "world" }, 12, function() stagehand.die() end)
    end)
end

function update(dt) probe.update() end
