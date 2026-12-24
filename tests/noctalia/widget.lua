-- Runs the real widget.luau with a pretend shell around it: luajit widget.lua <widget.luau>
local now, files, reads, interval, drawn, tip, started, told = 1000, {}, 0, nil, nil, nil, nil, nil
local real = os.time
os.time = function() return now end
noctalia = {
  fileInfo = function(p) return files[p] and { mtime = files[p].mtime, size = 1, isDir = false } end,
  readFile = function(p) reads = reads + 1; return files[p].text end,
  fileExists = function(p) return files[p] ~= nil end,
  expandPath = function(p) return (p:gsub("^~", "/home/me")) end,
  json = { decode = function(v) if v == "broken" then return nil, "broken" end return v end },
  setUpdateInterval = function(ms) interval = ms end,
  runAsync = function(argv) started = argv; return true end,
  notifyError = function(_, text) told = text end,
}
local function node(kind) return function(props, children) return { kind = kind, props = props, children = children } end end
ui = { ring = node("ring"), label = node("label"), row = node("row"), column = node("column") }
barWidget = { render = function(t) drawn = t end, setTooltip = function(t) tip = t end, isVertical = function() return false end }

local FILE, APP = "~/.local/state/update-all/status.json", "~/.local/bin/update-all"
local function shows()
  local text = {}
  for _, c in ipairs(drawn.children) do table.insert(text, c.kind == "ring" and string.format("%.2f", c.props.progress) or c.props.text) end
  return table.concat(text, " ")
end
local function tells()
  if type(tip) == "string" then return tip end
  local text = {}
  for _, r in ipairs(tip) do table.insert(text, r[1] .. ": " .. r[2]) end
  return table.concat(text, "; ")
end
local function is(got, want) if got ~= want then error(string.format("wanted [%s] got [%s]", want, tostring(got)), 2) end end
local function write(change)
  local s = { version = 1, written = now, checked = now, programs = 10, current = 9, ready = 0, waiting = 0, not_checked = {} }
  for k, v in pairs(change) do s[k] = v end
  files[FILE] = { mtime = now, text = s }
end

dofile(arg[1])
is(shows(), "0.00"); is(tells(), "Equinox has not checked anything yet. Click to open it."); is(interval, 30000)
write({}); now = now + 30; update()
is(shows(), "0.90"); is(tells(), "Up to date: 9 of 10 programs; Ready to update: 0; Last check: just now")
-- Read once as long as its time stays the same, but the age goes on.
is(reads, 1); now = now + 7200; update(); is(reads, 1); is(tells(), "Up to date: 9 of 10 programs; Ready to update: 0; Last check: 2 hours ago")
write({ ready = 3, waiting = 2, not_checked = { "System", "a", "b", "c" } }); update()
is(shows(), "0.90 3 ?"); is(tells(), "Up to date: 9 of 10 programs; Ready to update: 3; Waiting for you: 2; Could not be checked: System, a, b and 1 more; Last check: just now")
-- Written again within the same second: the time is the same, the content is not.
write({ ready = 4 }); update(); is(shows(), "0.90 4")
-- A run, and its end by a crash.
write({ ready = 3, running = { done = 1, total = 4, name = "npm" } }); update()
is(shows(), "0.25"); is(tells(), "Updating now: 1 of 4 done; At work on: npm; Last check: just now"); is(interval, 2000)
now = now + 149; update(); is(shows(), "0.25")
now = now + 1; update(); is(shows(), "0.90 3"); is(interval, 30000); is(tells(), "Up to date: 9 of 10 programs; Ready to update: 3; Last check: 2 minutes ago")
-- What cannot be used is not shown as if it were known.
files[FILE] = { mtime = now + 1, text = "broken" }; now = now + 5; update(); is(shows(), "0.00")
now = now + 1; write({ version = 2 }); update(); is(shows(), "0.00")
now = now + 1; write({ programs = 0, current = 0 }); update(); is(shows(), "0.00")
files[FILE] = nil; update(); is(tells(), "Equinox has not checked anything yet. Click to open it.")
onClick(); is(started, nil); is(told, "Equinox could not be opened. Is it installed?")
files[APP] = {}; onRightClick(); is(started[1], "/home/me/.local/bin/update-all"); is(#started, 1)
os.time = real
print("ok")
