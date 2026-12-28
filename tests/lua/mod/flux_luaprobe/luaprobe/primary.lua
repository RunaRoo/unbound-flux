require "/luaprobe/probe.lua"

-- The monster's primary status script: only what it is given.
function init() probe.surface("primary") end
function update(dt) end
function applyDamageRequest(request) return {} end
