--!nonstrict
-- A ring for how much is up to date, and the number of updates that are ready.
-- The app writes the file. This only reads it: nothing is checked, started or asked from here.
local FILE = "~/.local/state/update-all/status.json"
local APP = "~/.local/bin/update-all"
local VERSION = 1
-- During a run the app writes at least once a minute. Two signs may be late; after that the run is taken for broken off.
local SIGN = 150

local status = nil
local read = nil -- the time of the file that was read

-- Whole seconds only, so a file that is as young as this moment may still change without a new time, and is read again.
local function look(now)
  local info = noctalia.fileInfo(FILE)
  if not info then
    status, read = nil, nil
  elseif info.mtime ~= read then
    local text = noctalia.readFile(FILE)
    local found = text and noctalia.json.decode(text)
    status = type(found) == "table" and found.version == VERSION and found or nil
    read = now > info.mtime and info.mtime or nil
  end
end

local function many(n, one)
  return string.format("%d %s%s", n, one, n == 1 and "" or "s")
end

local function ago(seconds)
  if seconds < 60 then
    return "just now"
  elseif seconds < 3600 then
    return many(math.floor(seconds / 60), "minute") .. " ago"
  elseif seconds < 86400 then
    return many(math.floor(seconds / 3600), "hour") .. " ago"
  end
  return many(math.floor(seconds / 86400), "day") .. " ago"
end

-- The first three names, and how many more.
local function names(all)
  local text = table.concat(all, ", ", 1, math.min(#all, 3))
  return #all > 3 and string.format("%s and %d more", text, #all - 3) or text
end

local function share(part, all)
  return all > 0 and math.min(part / all, 1) or 0
end

local function tooltip(now, run)
  if not status then
    return "Equinox has not checked anything yet. Click to open it."
  end
  local rows = {}
  if run then
    table.insert(rows, { "Updating now", string.format("%d of %d done", run.done, run.total) })
    if run.name ~= "" then
      table.insert(rows, { "At work on", run.name })
    end
  else
    table.insert(rows, { "Up to date", string.format("%d of %d programs", status.current, status.programs) })
    table.insert(rows, { "Ready to update", tostring(status.ready) })
    if status.waiting > 0 then
      table.insert(rows, { "Waiting for you", tostring(status.waiting) })
    end
    if #status.not_checked > 0 then
      table.insert(rows, { "Could not be checked", names(status.not_checked) })
    end
  end
  table.insert(rows, { "Last check", ago(now - status.checked) })
  return rows
end

function update()
  local now = os.time()
  look(now)
  -- In the file a run that is not going on is `null`, which some readers hand over as something other than nil.
  local run = status and type(status.running) == "table" and math.abs(now - status.written) < SIGN and status.running or nil
  noctalia.setUpdateInterval(run and 2000 or 30000)

  local colour = status and "primary" or "on_surface_variant"
  local progress = 0
  if run then
    progress = share(run.done, run.total)
  elseif status then
    progress = share(status.current, status.programs)
  end
  local parts = { ui.ring({ key = "ring", width = 16, height = 16, thickness = 3, progress = progress, fill = colour, track = colour .. "/0.25" }) }
  if status and not run then
    if status.ready > 0 then
      table.insert(parts, ui.label({ key = "ready", text = tostring(status.ready), fontWeight = "bold" }))
    end
    if #status.not_checked > 0 then
      table.insert(parts, ui.label({ key = "unknown", text = "?", fontWeight = "bold", color = "on_surface_variant" }))
    end
  end
  barWidget.render((barWidget.isVertical() and ui.column or ui.row)({ gap = 4, align = "center" }, parts))
  barWidget.setTooltip(tooltip(now, run))
end

function onClick()
  if not noctalia.fileExists(APP) or not noctalia.runAsync({ noctalia.expandPath(APP) }) then
    noctalia.notifyError("Equinox", "Equinox could not be opened. Is it installed?")
  end
end

onRightClick = onClick

update()
