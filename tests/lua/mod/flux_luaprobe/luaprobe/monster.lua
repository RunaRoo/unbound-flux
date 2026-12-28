require "/luaprobe/common.lua"

function init()
  P = entity.position()
  P = { math.floor(P[1]), math.floor(P[2]) }
  makeState("monster", { "config", "entity", "mcontroller", "status", "animator", "monster", "actormc" }, { "monster", "mcontroller", "status" }, 12, function()
    status.addEphemeralEffect("luaprobeeffect", 600)
  end)
end

function update(dt) probe.update() end
