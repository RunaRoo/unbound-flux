function build(directory, config, parameters, level, seed)
  if parameters.probe then
    require "/luaprobe/probe.lua"
    probe.surface("builder")
    probe.emit("builder", "arguments", "ok", probe.show({ directory, config, parameters, level or "none", seed or "none" }, 0))
  end
  config.price = (level or 1) * 1.5
  parameters.built = { level = level, seed = seed, zero = 0 / 1, half = 0.5 }
  return config, parameters
end
