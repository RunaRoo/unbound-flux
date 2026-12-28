require "/luaprobe/common.lua"

function init()
  P = entity.position()
  P = { math.floor(P[1]), math.floor(P[2]) }
  makeState("npc", { "config", "entity", "status", "npc", "actormc" }, { "npc" }, 12, function()
    npc.setItemSlot("primary", "luaprobeactive")
  end)
end

function update(dt) probe.update() end
