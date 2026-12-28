-- Shared by every probe script: helpers the cases use, and the update loop.
require "/luaprobe/probe.lua"
require "/luaprobe/cases.lua"

function at(dx, dy) return { P[1] + dx, P[2] + dy } end
function rect(x0, y0, x1, y1) return { P[1] + x0, P[2] + y0, P[1] + x1, P[2] + y1 } end

-- kind: name in the log; sections: from cases.txt; fuzz: tables that get
-- every wrong argument; per: cases per update; after: called once when done.
function makeState(kind, sections, fuzz, per, after)
  ids = {}
  state = probe.start(kind, sections, fuzz)
  state.per, state.after = per, after
end

function probe.update()
  if not state or state.done then return end
  if probe.step(state, state.per) then
    state.done = true
    probe.emit(state.kind, "END", "ok", tostring(#state.cases))
    if state.after then state.after() end
  end
end
