require "/luaprobe/common.lua"

function init()
  P = entity.position()
  P = { math.floor(P[1]), math.floor(P[2]) }
  makeState("projectile", { "config", "entity", "mcontroller", "projectile" }, { "projectile", "mcontroller" }, 12)
end

function update(dt) probe.update() end
