-- Test fixture (not shipped): a made-up "guard" script that exercises what a
-- presence-reacting script needs — roster tracking with joins / leaves /
-- rejoins, a grace period after world changes, a debounced run that a newer
-- event or a world change cancels, favourites, sleep gating and `#` restores.

local GRACE_MS = 5000
local ENABLE_PARAM = "GuardOn"
local RESET = { "#Pulse=true", "#Shown=false", "@sleep 150", "Stage=0" }
local QUIET = { "Shown=false", "Stage=0" }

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
    if now() - state.last_world <= GRACE_MS then
        log("guard: too soon after a world change")
        return
    end
    if truthy(osc_get(ENABLE_PARAM, true)) then
        param_script(RESET)
    end
    if sleep_phase() == "sleep" and next(state.users) ~= nil and not friend_here() then
        log("guard: asleep without a friend; quiet list")
        param_script(QUIET)
    end
end

local function schedule(why)
    log("guard: " .. why)
    debounce("guard", 0, guard)
end

on("world_changed", function(w)
    cancel("guard")
    state.last_world = now()
    state.users = {}
end)

on("player_joined", function(p)
    if p.is_local then
        return
    end
    local k = key_of(p)
    if state.users[k] then
        return
    end
    state.users[k] = true
    if state.last_left == k then
        log(p.name .. " rejoined; skipped")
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
