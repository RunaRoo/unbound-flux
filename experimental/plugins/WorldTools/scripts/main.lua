local DEFAULT_PROTECTION_ID = 65532

local function splitWords(text)
  local words = {}
  for word in string.gmatch(text or "", "%S+") do
    table.insert(words, word)
  end
  return words
end

local function integer(value, label)
  local number = tonumber(value)
  if number == nil or number ~= math.floor(number) then
    error((label or "value") .. " must be an integer")
  end
  return number
end

local function reply(context, message)
  flux.player.reply(context.connectionId, message)
end

local function location(context)
  local value = flux.player.location(context.connectionId)
  if value.world == nil then error("player has no active Rust World") end
  return value
end

local function formatPermissions(values)
  if values == nil or #values == 0 then return "none" end
  return table.concat(values, ", ")
end

function command_worldtools(context)
  local args = splitWords(context.arguments)
  local subcommand = string.lower(args[1] or "")
  local current = location(context)

  if subcommand == "info" then
    local x = args[2] and integer(args[2], "x") or math.floor(current.x or 0)
    local y = args[3] and integer(args[3], "y") or math.floor(current.y or 0)
    local info = flux.world.protectionAt(current.world, x, y)
    reply(context, string.format(
      "Tile %d,%d | dungeonId=%d | protected=%s | world=%s",
      x, y, info.dungeonId, tostring(info.protected), current.world
    ))
    return
  end

  if subcommand == "protect" then
    if #args < 5 then error("Usage: /worldtools protect <x1> <y1> <x2> <y2> [dungeonId]") end
    local x1 = integer(args[2], "x1")
    local y1 = integer(args[3], "y1")
    local x2 = integer(args[4], "x2")
    local y2 = integer(args[5], "y2")
    local dungeonId = args[6] and integer(args[6], "dungeonId") or DEFAULT_PROTECTION_ID
    local assigned = flux.world.protectRegion(current.world, x1, y1, x2, y2, dungeonId)
    reply(context, string.format(
      "Protected %d tiles in %d sectors with dungeonId %d.",
      assigned.affectedTiles, assigned.affectedSectors, dungeonId
    ))
    return
  end

  if subcommand == "unprotect" or subcommand == "reprotect" then
    local dungeonId = integer(args[2], "dungeonId")
    local enabled = subcommand == "reprotect"
    flux.world.setDungeonProtected(current.world, dungeonId, enabled)
    reply(context, string.format("DungeonId %d protection %s.", dungeonId, enabled and "enabled" or "disabled"))
    return
  end

  if subcommand == "flush" then
    local sectors = flux.world.flush(current.world)
    reply(context, string.format("World persistence flush completed: %d dirty sectors written.", sectors))
    return
  end

  if subcommand == "permissions" then
    local connectionId = integer(args[2], "connectionId")
    local values = flux.commandPermissions.list(connectionId)
    reply(context, string.format("Connection %d permissions: %s", connectionId, formatPermissions(values)))
    return
  end

  if subcommand == "grant" or subcommand == "revoke" then
    local connectionId = integer(args[2], "connectionId")
    local permission = args[3]
    if permission == nil or permission == "" then error("permission is required") end
    local values
    if subcommand == "grant" then
      values = flux.commandPermissions.grant(connectionId, permission)
    else
      values = flux.commandPermissions.revoke(connectionId, permission)
    end
    reply(context, string.format(
      "%s '%s' for connection %d. Effective permissions: %s",
      subcommand == "grant" and "Granted" or "Revoked",
      permission,
      connectionId,
      formatPermissions(values)
    ))
    return
  end

  error("Usage: /worldtools <info|protect|unprotect|reprotect|flush|permissions|grant|revoke> [...]")
end
