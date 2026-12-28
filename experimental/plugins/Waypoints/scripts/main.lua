local function splitWords(text)
  local words = {}
  for word in string.gmatch(text or "", "%S+") do
    table.insert(words, word)
  end
  return words
end

local function storagePath(uuid)
  return "Player/" .. uuid .. "/Waypoints.json"
end

local function loadWaypoints(uuid)
  local document = flux.storage.readJson(storagePath(uuid))
  if document == nil then
    return { version = 1, waypoints = {} }
  end
  document.waypoints = document.waypoints or {}
  return document
end

local function saveWaypoints(uuid, document)
  flux.storage.writeJsonAtomic(storagePath(uuid), document)
end

local function reply(context, message)
  flux.player.reply(context.connectionId, message)
end

function command_wp(context)
  local args = splitWords(context.arguments)
  local subcommand = string.lower(args[1] or "help")
  local name = args[2]
  local document = loadWaypoints(context.playerUuid)

  if subcommand == "help" then
    reply(context, "/wp list | /wp set <name> | /wp remove <name> | /wp tp <name> | /wp info <name>")
    return
  end

  if subcommand == "list" then
    local names = {}
    for waypointName, _ in pairs(document.waypoints) do table.insert(names, waypointName) end
    table.sort(names)
    if #names == 0 then reply(context, "You have no waypoints")
    else reply(context, "Waypoints: " .. table.concat(names, ", ")) end
    return
  end

  if name == nil or name == "" then
    reply(context, "Waypoint name is required")
    return
  end

  if subcommand == "set" then
    local location = flux.player.location(context.connectionId)
    document.waypoints[name] = {
      world = location.world,
      x = location.x,
      y = location.y,
      createdAt = os.time()
    }
    saveWaypoints(context.playerUuid, document)
    reply(context, "Waypoint '" .. name .. "' saved")
    return
  end

  local waypoint = document.waypoints[name]
  if waypoint == nil then
    reply(context, "Waypoint '" .. name .. "' does not exist")
    return
  end

  if subcommand == "remove" then
    document.waypoints[name] = nil
    saveWaypoints(context.playerUuid, document)
    reply(context, "Waypoint '" .. name .. "' removed")
  elseif subcommand == "info" then
    reply(context, string.format("%s | World: %s | Position: %.2f, %.2f", name, waypoint.world, waypoint.x, waypoint.y))
  elseif subcommand == "tp" then
    flux.player.warp(context.connectionId, waypoint.world, waypoint.x, waypoint.y)
    reply(context, "Warping to '" .. name .. "'")
  else
    reply(context, "Unknown /wp subcommand '" .. subcommand .. "'")
  end
end
