-- Lua API probe (test-only). Runs the cases of one script kind and logs
--   LUAPROBE|<kind>|<case>|ok or err or shape|<values>
-- in a notation that keeps apart what JSON would merge: integers and floats,
-- nil, NaN, empty tables. The logging uses only plain Lua and sb.logInfo.

local insert, concat, sort = table.insert, table.concat, table.sort
local mathType, floor = math.type, math.floor

local function number(v)
  if v ~= v then return "nan" end
  if v == math.huge then return "inf" end
  if v == -math.huge then return "-inf" end
  if mathType(v) == "integer" then return string.format("%d", v) end
  local text = string.format("%.5g", v)
  if text == "-0" then text = "0" end
  return text .. "f"
end

local function text(v)
  v = string.gsub(v, "[%c|\\]", function(c) return string.format("\\%d", string.byte(c)) end)
  if #v > 300 then
    local h = 0
    for i = 1, #v do h = (h * 31 + string.byte(v, i)) % 4294967296 end
    v = string.sub(v, 1, 200) .. "...#" .. #v .. ":" .. string.format("%d", h)
  end
  return v
end

local function show(v, depth)
  local kind = type(v)
  if kind == "number" then return number(v) end
  if kind == "string" then return '"' .. text(v) .. '"' end
  if kind == "nil" or kind == "boolean" then return tostring(v) end
  if kind ~= "table" then return "<" .. kind .. ">" end
  if depth > 12 then return "<deep>" end
  local keys, sequence = {}, 0
  for k in pairs(v) do insert(keys, k) end
  for _, k in ipairs(keys) do
    if mathType(k) == "integer" and k >= 1 and k <= #keys then sequence = sequence + 1 end
  end
  local out = {}
  if sequence == #keys then
    for i = 1, #keys do out[i] = show(v[i], depth + 1) end
    return "[" .. concat(out, ",") .. "]"
  end
  for i, k in ipairs(keys) do
    local name = type(k) == "string" and text(k) or "(" .. show(k, depth + 1) .. ")"
    out[i] = name .. "=" .. show(v[k], depth + 1)
  end
  sort(out)
  return "{" .. concat(out, ",") .. "}"
end

-- Only the types, for answers that are random or differ by time or id.
local function shape(v, depth)
  if type(v) == "number" then return mathType(v) end
  if type(v) ~= "table" then return type(v) end
  if depth > 3 then return "table" end
  local seen, out = {}, {}
  for k, item in pairs(v) do
    local s = (type(k) == "string" and k .. "=" or "") .. shape(item, depth + 1)
    if not seen[s] then seen[s] = true; insert(out, s) end
  end
  sort(out)
  return "{" .. concat(out, ",") .. "}"
end

probe = { show = show }

-- The n-th 4900 characters of a long answer, in pieces show() leaves whole.
function probe.part(value, n)
  local out, all = {}, show(value, 0)
  for from = (n - 1) * 4900 + 1, math.min(n * 4900, #all), 290 do insert(out, string.sub(all, from, math.min(from + 289, n * 4900))) end
  return out
end

local function emit(kind, name, status, value)
  -- One log line stays readable and under any line limit.
  if #value > 6000 then
    local h = 0
    for i = 1, #value do h = (h * 31 + string.byte(value, i)) % 4294967296 end
    value = string.sub(value, 1, 5000) .. "...#" .. #value .. ":" .. string.format("%d", h)
  end
  sb.logInfo("LUAPROBE|%s|%s|%s|%s", kind, text(name), status, value)
end
probe.emit = emit

function probe.run(kind, case)
  local name, flags, fn = case[1], case[2], case[3]
  local result = table.pack(pcall(fn))
  if not result[1] then
    local message = tostring(result[2])
    emit(kind, name, "err", text(string.match(message, "^[^\n]*") or ""))
    return
  end
  local out = {}
  for i = 2, result.n do
    out[#out + 1] = flags == "~" and shape(result[i], 0) or show(result[i], 0)
  end
  emit(kind, name, flags == "~" and "shape" or "ok", concat(out, " ; "))
end

-- Every global table with functions, and every name in it.
function probe.surface(kind)
  local env = _ENV or _G
  local names = {}
  for name, value in pairs(env) do
    if type(name) == "string" and not probe.own[name] then
      if type(value) == "table" and name ~= "_ENV" and name ~= "_G" and name ~= "_SBLOADED" and name ~= "self" and name ~= "storage" then
        for key, item in pairs(value) do
          insert(names, name .. "." .. tostring(key) .. ":" .. type(item))
        end
      else
        insert(names, name .. ":" .. type(value))
      end
    end
  end
  sort(names)
  for _, name in ipairs(names) do emit(kind, "global " .. name, "ok", "true") end
end

-- Calls that end, move or block the probe, or change what later cases see.
local skip = {
  -- The client cannot load the held item afterwards and leaves.
  ["activeItem.setInventoryIcon"] = true, ["activeItem.setInstanceValue"] = true, ["item.setCount"] = true, ["item.consume"] = true,
  ["stagehand.die"] = true, ["stagehand.setPosition"] = true, ["stagehand.setUniqueId"] = true,
  ["object.smash"] = true, ["object.setHealth"] = true, ["object.setUniqueId"] = true, ["object.setMaterialSpaces"] = true,
  ["monster.setUniqueId"] = true, ["npc.setUniqueId"] = true, ["world.setUniqueId"] = true,
  ["npc.setPersistent"] = true, ["npc.setKeepAlive"] = true,
  ["projectile.die"] = true, ["projectile.setTimeToLive"] = true, ["vehicle.destroy"] = true,
  ["projectile.processAction"] = true, ["effect.expire"] = true, ["effect.modifyDuration"] = true,
  ["status.setResource"] = true, ["status.modifyResource"] = true, ["status.setResourcePercentage"] = true,
  ["status.modifyResourcePercentage"] = true, ["status.consumeResource"] = true, ["status.overConsumeResource"] = true,
  ["status.applySelfDamageRequest"] = true, ["status.resetAllResources"] = true,
  ["status.clearAllPersistentEffects"] = true, ["status.clearEphemeralEffects"] = true, ["status.removeEphemeralEffect"] = true,
  ["world.setPlayerStart"] = true, ["world.setSkyTime"] = true, ["world.placeDungeon"] = true, ["world.tryPlaceDungeon"] = true,
  ["world.addBiomeRegion"] = true, ["world.expandBiomeRegion"] = true, ["world.pregenerateAddBiome"] = true,
  ["world.pregenerateExpandBiome"] = true, ["world.setLayerEnvironmentBiome"] = true, ["world.setPlanetType"] = true,
  ["world.setTileProtection"] = true, ["world.setDungeonId"] = true, ["world.setDungeonGravity"] = true,
  ["world.setDungeonBreathable"] = true, ["world.loadRegion"] = true, ["world.enqueuePlacement"] = true,
  ["world.setProperty"] = true, ["world.setUniverseFlag"] = true,
  ["mcontroller.setPosition"] = true, ["mcontroller.setXPosition"] = true, ["mcontroller.setYPosition"] = true,
  ["mcontroller.translate"] = true, ["root.createBiome"] = true,
  -- Vanilla crashes on an unknown quest (null pointer).
  ["root.questConfig"] = true,
  -- OpenStarbound: answers too long for its instruction limit, or calls that
  -- change the server or put people off it.
  ["root.assetsScan"] = true, ["root.allRecipes"] = true, ["root.getConfiguration"] = true, ["root.setConfiguration"] = true,
  ["root.getConfigurationPath"] = true, ["root.setConfigurationPath"] = true,
  ["universe.banClient"] = true, ["universe.disconnectClient"] = true, ["universe.adminBroadcast"] = true,
  ["universe.adminWhisper"] = true, ["universe.adminCommand"] = true, ["universe.setPvp"] = true, ["universe.unbanIp"] = true,
  ["universe.unbanUuid"] = true, ["universe.sendWorldMessage"] = true,
}
-- Answers that are random or depend on the clock or on entity ids.
local loose = {
  ["sb.nrand"] = true, ["sb.makeUuid"] = true, ["world.time"] = true, ["world.timeOfDay"] = true, ["world.day"] = true,
  ["world.skyTime"] = true, ["world.windLevel"] = true, ["entity.id"] = true, ["stagehand.id"] = true, ["world.players"] = true,
  ["root.generateName"] = true, ["root.monsterParameters"] = true, ["root.npcVariant"] = true, ["monster.seed"] = true, ["npc.seed"] = true,
  ["projectile.timeToLive"] = true, ["effect.duration"] = true, ["projectile.sourceEntity"] = true, ["effect.sourceEntity"] = true,
  ["world.spawnStagehand"] = true, ["activeItem.ownerEntityId"] = true, ["npc.humanoidIdentity"] = true,
}
-- Vanilla reads a null pointer for an item without a name.
local crashes = { ["root.createItem"] = { [""] = true, ["nil"] = true, ["nil,nil,nil"] = true, ["{}"] = true } }
local battery = {
  { "", function(f) return f() end },
  { "nil", function(f) return f(nil) end },
  { "nil,nil,nil", function(f) return f(nil, nil, nil) end },
  { "true", function(f) return f(true) end },
  { "1", function(f) return f(1) end },
  { "-1", function(f) return f(-1) end },
  { "1.5", function(f) return f(1.5) end },
  { "0/0", function(f) return f(0 / 0) end },
  { "'x'", function(f) return f("x") end },
  { "'1'", function(f) return f("1") end },
  { "{}", function(f) return f({}) end },
  { "{1}", function(f) return f({ 1 }) end },
  { "'x','y'", function(f) return f("x", "y") end },
  { "'x',1", function(f) return f("x", 1) end },
  { "'x',{}", function(f) return f("x", {}) end },
  { "{3,4},{5,6}", function(f) return f({ 3, 4 }, { 5, 6 }) end },
  { "{3,4},'x'", function(f) return f({ 3, 4 }, "x") end },
  { "1,2,3,4,5,6,7,8", function(f) return f(1, 2, 3, 4, 5, 6, 7, 8) end },
}

function probe.fuzzCases(only)
  local cases, tables = {}, {}
  for _, name in ipairs(only) do
    local value = _ENV[name]
    if type(value) == "table" then
      local keys = {}
      for key, item in pairs(value) do
        if type(item) == "function" and type(key) == "string" then insert(keys, key) end
      end
      sort(keys)
      for _, key in ipairs(keys) do
        local full = name .. "." .. key
        if not skip[full] and not string.find(key, "^log") then
          for _, args in ipairs(battery) do
            if not (crashes[full] and crashes[full][args[1]]) then
              insert(cases, { full .. "(" .. args[1] .. ")", loose[full] and "~" or "",
                function() return args[2](value[key]) end })
            end
          end
        end
      end
    end
  end
  return cases
end

-- Runs `cases` a few per call; true when finished.
function probe.step(state, count)
  for _ = 1, count do
    local case = state.cases[state.next]
    if not case then return true end
    state.next = state.next + 1
    probe.run(state.kind, case)
  end
  return state.cases[state.next] == nil
end

-- The whole programme of one entity: surface, its cases, then the fuzz.
function probe.start(kind, sections, fuzz)
  probe.surface(kind)
  local cases = {}
  for _, section in ipairs(sections) do
    for _, case in ipairs(probeCases[section]) do insert(cases, case) end
  end
  for _, case in ipairs(probe.fuzzCases(fuzz)) do insert(cases, case) end
  return { kind = kind, cases = cases, next = 1 }
end

function probe.grid(fn, stepX, stepY)
  local out = {}
  for dy = -12, 12, stepY or 3 do
    for dx = -24, 24, stepX or 4 do
      insert(out, show(fn({ P[1] + dx, P[2] + dy }), 0))
    end
  end
  -- Run lengths keep the line short.
  local runs, last, count = {}, nil, 0
  for _, item in ipairs(out) do
    if item == last then count = count + 1
    else
      if last then insert(runs, count .. "x" .. last) end
      last, count = item, 1
    end
  end
  insert(runs, count .. "x" .. last)
  return concat(runs, " ")
end

probe.own = {}
for _, name in ipairs({ "probe", "probeCases", "P", "init", "update", "uninit", "die", "build", "state", "ids",
  "at", "rect", "base", "makeState", "wait", "activate", "destroy", "applyDamageRequest", "interact" }) do probe.own[name] = true end
