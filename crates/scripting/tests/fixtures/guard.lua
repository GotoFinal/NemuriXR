-- Test fixture (not shipped): a made-up "guard" script that exercises what a
-- presence-reacting script needs — roster tracking with joins / leaves /
-- rejoins, a grace period after world changes, a debounced run that a newer
-- event or a world change cancels, favourites, sleep gating and `#` restores.
-- Its knobs are settings (edited in the Scripts tab).

local cfg = settings {
    { key = "grace_ms", type = "number", label = "World change grace (ms)", integer = true,
      min = 0, max = 60000, step = 100, default = 5000,
      help = "Ignore joins and leaves this soon after a world change." },
    { key = "enable_param", type = "string", label = "Enable parameter", max_length = 64, default = "GuardOn",
      help = "Avatar parameter that switches the reset on (missing = on; empty = always on)." },
    { key = "quiet_when", type = "choice", label = "Quiet list when", options = { "asleep", "never" }, default = "asleep" },
    { key = "reset", type = "lines", label = "Reset list", group = "Lists", help = "param_script lines",
      default = { "#Pulse=true", "#Shown=false", "@sleep 150", "Stage=0" } },
    { key = "quiet", type = "lines", label = "Quiet list", group = "Lists", default = { "Shown=false", "Stage=0" } },
    { key = "ignore", type = "list", label = "Never react to", group = "Lists",
      help = "Display names", default = {} },
    { key = "verbose", type = "bool", label = "Log details", default = true },
}

local ignored = {}
for _, name in ipairs(cfg.ignore) do
    ignored[name] = true
end

local function note(msg)
    if cfg.verbose then
        log(msg)
    end
end

state.users = {}
state.last_left = ""
state.last_world = now()

local function key_of(p)
    return p.user_id or p.name
end

local function friend_here()
    for k in pairs(state.users) do
        if is_favorite(k, "friend") then
            return true
        end
    end
    return false
end

-- Avatar parameters arrive as booleans or numbers.
local function truthy(v)
    if type(v) == "boolean" then
        return v
    elseif type(v) == "number" then
        return v > 0
    end
    return false
end

local function guard()
    if now() - state.last_world <= cfg.grace_ms then
        note("guard: too soon after a world change")
        return
    end
    if cfg.enable_param == "" or truthy(osc_get(cfg.enable_param, true)) then
        param_script(cfg.reset)
    end
    if cfg.quiet_when == "asleep" and sleep_phase() == "sleep" and next(state.users) ~= nil and not friend_here() then
        note("guard: asleep without a friend; quiet list")
        param_script(cfg.quiet)
    end
end

local function schedule(why)
    note("guard: " .. why)
    debounce("guard", 0, guard)
end

on("world_changed", function(w)
    cancel("guard")
    state.last_world = now()
    state.users = {}
end)

on("player_joined", function(p)
    if p.is_local or ignored[p.name] then
        return
    end
    local k = key_of(p)
    if state.users[k] then
        return
    end
    state.users[k] = true
    if state.last_left == k then
        note(p.name .. " rejoined; skipped")
        return
    end
    schedule(p.name .. " joined")
end)

on("player_left", function(p)
    local k = key_of(p)
    if not state.users[k] then
        return
    end
    state.users[k] = nil
    state.last_left = k
    if friend_here() or next(state.users) == nil then
        return
    end
    schedule(p.name .. " left")
end)
