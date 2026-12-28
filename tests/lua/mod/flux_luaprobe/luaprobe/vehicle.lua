require "/luaprobe/common.lua"

function init()
  P = entity.position()
  P = { math.floor(P[1]), math.floor(P[2]) }
  makeState("vehicle", { "config", "entity", "mcontroller", "animator", "vehicle" }, { "vehicle" }, 12)
end

function update(dt) probe.update() end
