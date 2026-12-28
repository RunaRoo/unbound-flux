require "/luaprobe/common.lua"

function init()
  P = activeItem.ownerPosition and activeItem.ownerPosition() or mcontroller.position()
  P = { math.floor(P[1]), math.floor(P[2]) }
  makeState("activeitem", { "config", "activeitem", "animator" }, { "activeItem", "item" }, 12)
end

function update(dt, fireMode, shiftHeld) probe.update() end
function activate(fireMode, shiftHeld) end
