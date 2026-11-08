# Event scripts

NemuriXR can run small **sandboxed scripts** that react to VRChat and sleep
events — someone joining your instance, a world change, an avatar parameter,
falling asleep — and respond by setting avatar parameters, writing to the
chatbox or running a command you defined.

Scripts are written in **Lua** — precisely [Luau](https://luau.org), the Lua
dialect Roblox built — and live in:

```
~/.config/nemurixr/scripts/*.lua         ($XDG_CONFIG_HOME/nemurixr/scripts)
```

(`*.luau` works too.)

**Why Luau?** It is Lua 5.1 — the syntax most people who know "some Lua" know —
with a sandbox that was built for running untrusted scripts: read-only
libraries, no file/OS/module access, memory limits and interrupts to stop
runaway code. It also adds a few optional extras you can use or ignore:
compound assignment (`n += 1`), `continue` in loops, string interpolation
(`` `{p.name} joined` ``) and optional type annotations
(`local n: number = 0`).

Manage scripts in the desktop app's **Scripts** tab: switch each script on or
off, see whether it's running, its last error and a live log, open the folder,
reload, or edit a script in place.

- **New scripts are off** until you switch them on (also ones you drop into the
  folder by hand).
- A running script **reloads when its file changes** (state is reset).
- A script that **fails to compile** shows the error and is retried when the
  file changes (or on Reload).
- A script that **errors repeatedly** (5 errors within 5 minutes) is stopped,
  switched off, and its last error is shown.
- The folder is created (empty) on first run. Scripts are never copied in for
  you; see [the example](#example-react-to-arrivals) to start from.

```lua
-- hello.lua
on("player_joined", function(p)
    if not p.is_local then
        log(p.name .. " joined")
    end
end)

on("sleep_phase", function(e)
    if e.new == "sleep" then
        osc_send("SleepMode", true)
    end
end)
```

## Events

Register handlers with `on(event, function(e) … end)`. Each handler gets one
table argument. Events that happened before the script started are never
delivered.

| Event | Fields | When |
|---|---|---|
| `sleep_phase` | `old`, `new` (also `phase`), `trigger` | NemuriXR's sleep phase changes. Phases: `"awake"`, `"prepare"`, `"sleep"`; trigger: `"manual"`, `"schedule"`, `"detection"`. |
| `world_changed` | `world_id` (`wrld_…`), `instance` (full location `wrld_…:…`), `world_name`, `left` | You entered an instance (`left == false`), or left one / VRChat closed (`left == true`, other fields empty). From the VRChat log. |
| `player_joined` | `name`, `user_id` (`usr_…`, or `nil` if the log didn't include it), `is_local` | Someone (including you: `is_local`) joined your instance. From the VRChat log; works without the VRChat API. Joining a world reports everyone already there as joins, a few seconds after `world_changed`. |
| `player_left` | same as `player_joined` | Someone left. |
| `avatar_changed` | `avatar_id` (`avtr_…`) | VRChat's `/avatar/change`. |
| `osc` | `name` (without `/avatar/parameters/`), `value` (boolean or number) | An avatar parameter VRChat sent. Only delivered to scripts that register an `osc` handler. Can be frequent — keep the handler cheap. |

### Timers and debounce

| Function | |
|---|---|
| `after(ms, fn)` → id | Run `fn()` once after `ms`. |
| `every(ms, fn)` → id | Run `fn()` every `ms` (at least 50 ms). |
| `debounce(key, ms, fn)` → id | Run `fn()` after `ms`, **replacing** any pending *or running* run with the same `key` — like a `CancellationTokenSource`: the older run is cancelled. |
| `cancel(key)` / `cancel(id)` → boolean | Cancel a debounce key, or a timer by id. |

Handlers of one script **never run at the same time**, so `state`, globals and
upvalues need no locking. The only place a handler pauses is a wait inside
`param_script` (`@sleep`, and the 100 ms restore delay); while it waits, the
script keeps receiving events, and if one of them calls `debounce` with the
same key, the waiting run is cancelled. A cancelled run stops at once — it
can't catch the cancellation (`pcall`, `xpcall` and `coroutine.resume` pass it
on) and sends nothing more, except that `param_script` still restores the `#`
parameters it changed. Each script runs on its own thread, so one script never
delays another. Waits also work inside `pcall` and inside your own coroutines.

## Host API

These are the only things a script can reach outside the sandbox. Absent
values are `nil`.

| Function | Returns | |
|---|---|---|
| `osc_send(name, value)` | boolean | Set avatar parameter `name` (`/avatar/parameters/<name>`). The value is converted to the parameter's real type as reported by VRChat's OSCQuery: bool, int (numbers truncate) or float; `true`/`false` ↔ 1/0; strings use the `param_script` rules. Returns `false` if the type isn't known (not on this avatar, or VRChat not reachable) — then a boolean is sent as a bool, a whole number as an int and any other number as a float. |
| `osc_get(name, default)` | value | The parameter's current value (boolean or number), or `default` (`nil` if left out) if the avatar doesn't have it / nothing is known. Read live from VRChat's OSCQuery when reachable, else the last value received/sent. |
| `param_script(lines)` | number | Run a parameter list (a table of strings, or one multi-line string) — see below. Returns how many parameters were set. |
| `chatbox(text)` | boolean | Post to VRChat's chatbox (`/chatbox/input`, sent immediately, no notification sound). Cut to 144 characters / 9 lines. At most one message per 1.5 s across all scripts; a message sent sooner is held and the newest held message goes out when allowed. |
| `log(x)` | | A line in the Scripts tab's log (any value, converted with `tostring`). `print(...)` works too (arguments separated by tabs); `debug(...)` logs at detail level. |
| `now()` | number | Wall-clock milliseconds since the Unix epoch. |
| `state` | table | A per-script table for keeping things between events (reset on reload). Globals and top-level locals last as long too — `state` is just a handy place. |
| `sleep_phase()` | string | `"awake"`, `"prepare"` or `"sleep"`. |
| `me()` | table | `{ id, name, signed_in }` — you, from the VRChat log (else NemuriXR's VRChat sign-in); `signed_in` = NemuriXR is signed in to the VRChat API. |
| `players()` | table | Everyone in the current instance (including you), as a list: `{ name, user_id, is_local }` each. |
| `is_favorite(user_id, group)` | boolean | Is the user in your VRChat favourites? `group`: `"friend"` = any favourite-friend group, or a group's name (`"group_0"`) or display name. Uses NemuriXR's existing VRChat sign-in; the list is cached ~6 h and fetched through the app's rate limiter. `false` when signed out (or `user_id` is `nil`). Scripts never see your password or session. |
| `my_status()` | table | `{ status, description }` of your VRChat account (`"join me"`, `"active"`, `"ask me"`, `"busy"`), refreshed at most every ~2 s; empty strings when signed out. |
| `run_command(name)` | boolean | Start a command **you defined** under *Scripts → Commands for scripts* (run with `sh -c`). Scripts can only pick a name; they never supply a command line. At most once per second per name. `false` if there's no such command. |

Globals you assign (`count = 0`) belong to your script; `_G` is your script's
global table. Built-in names can be shadowed (`string = …`) but not changed for
anyone else, and setting one to `nil` brings the built-in back.

### Parameter lists (`param_script`)

A small line-based syntax for setting avatar parameters in sequence:

| Line | Meaning |
|---|---|
| `name=value` | Set `name`. The value is converted to the parameter's type; for a **bool only `true`, `1` and `1.0` are true**; numbers accept `true`/`false` as 1/0. |
| `name` | Same as `name=1`. |
| `#name=value` | Remember `name`'s current value, set it, and put the remembered value back **100 ms after the whole list** has run (in the order they were remembered; a name remembered twice keeps its first value). |
| `@sleep <ms>` | Wait (at most 10 minutes). |

Lines and their parts are trimmed (`Go/Stationary = 0`, an indented
multi-line string). A parameter the current avatar doesn't have is skipped and
logged.

A **malformed line** (`@sleep x`, an empty entry, `=1`, a `@sleep` over
10 minutes) is **skipped with a warning** that names its line number and text —
in the Scripts tab's log and in NemuriXR's own log — and the valid lines still
run, in order, with their `#` restores and `@sleep`s. The same bad line is
reported at most once a minute per script (the next report says how many times
it repeated), so a list that runs on every join doesn't flood the log. Lists
are capped at 1000 lines; the rest are skipped with one warning. (In the
multi-line-string form, blank lines are simply ignored.)

If the run is cancelled (see `debounce`) or the script is stopped, the
remaining lines are skipped but the `#` parameters are still restored after the
100 ms.

```lua
param_script({
    "#ResetPulse=true",   -- pulse: true now, back to what it was 100 ms later
    "Stage=0",
    "@sleep 250",
    "MenuPage=0",
})
```

## Sandbox and limits

Scripts can't read or write files, open network connections, start processes,
load modules (`require` is removed) or compile code at run time (`load` and
`loadstring` are removed, and script files are only ever loaded as source
text, never as precompiled bytecode). Everything outside the script goes
through the host API above.

What's available is Luau's safe standard library: `string`, `table`, `math`,
`bit32`, `utf8`, `buffer`, `coroutine`, `os.clock`/`os.time`/`os.date` and
`debug.traceback`. `io`, the rest of `os` and `debug`, `getfenv`/`setfenv` and
`string.dump` aren't there. The libraries and the built-in metatables (such as
strings') are read-only. Each script has its own Lua state, so scripts can't
see or change each other.

| Limit | Value |
|---|---|
| Steps per callback (top level, each handler, each timer run): function calls and loop iterations, counted by Luau's interrupt | 1 000 000 |
| Busy time per callback (wall clock, *not* counting `param_script` waits and host lookups such as OSCQuery or the VRChat API) | 2 s |
| Total time per callback, including waits | 15 min |
| Call depth per callback (Lua functions, `pcall`s and host functions on the stack; Luau has no tail-call elimination) | 200 |
| Memory per script (everything it holds: strings, tables, functions, coroutines) | 8 MiB |
| Handlers · timers per script | 64 · 64 |
| `every` interval · timer delay | ≥ 50 ms · ≤ 24 h |
| Script file size | 256 KiB |
| Errors before the script is stopped and switched off | 5 within 5 min |
| Queued events per script (extra ones are dropped and logged) | 1024 |

Running out of steps or time ends that callback with an error that `pcall`,
`xpcall` and `coroutine.resume` can't catch (they pass it on); the script keeps
running unless that happens repeatedly. Running out of memory, too deep a call
or `error(…)` are ordinary Lua errors that `pcall` can catch. Script files must
be named `[A-Za-z0-9_.-]+.lua` (or `.luau`; no leading dot); symlinks are not
followed.

Where scripts can affect things:

- **Avatar parameters and the chatbox** — sent to the OSC target from the OSC
  tab (VRChat, discovered over OSCQuery).
- **Commands** — only the named ones you defined, and only from the desktop app:
  the in-headset overlay can't change any scripting setting (scripts, commands,
  OSC input), and the desktop's general settings save doesn't touch them either.
- **VRChat API** — read-only (favourites, your status), rate-limited, through
  the existing signed-in client; the session cookie stays in the keyring and
  backend.

## Receiving avatar parameters (OSC input)

VRChat sends avatar parameters to its OSC output, normally UDP 9001 — a port
other OSC apps (VRCOSC, face tracking, routers…) usually own. NemuriXR doesn't
compete for it. While at least one script runs, it advertises itself as an
**OSCQuery** service, the way those apps do, and VRChat sends to it *as well*:

1. A UDP socket on a free port receives OSC.
2. A tiny HTTP server answers OSCQuery: `/?HOST_INFO` (`OSC_IP` 127.0.0.1,
   `OSC_PORT` = that UDP port) and a namespace with `/avatar/change` and
   `/avatar/parameters` — what VRChat looks for in a receiver.
3. mDNS announces `_oscjson._tcp` (the HTTP port) and `_osc._udp` (the UDP
   port) as `NemuriXR-<pid>`.

Both sockets listen on all interfaces (VRChat runs under Proton and may reach
the service at the LAN address mDNS announced), but any datagram or connection
whose source isn't one of this machine's own addresses is dropped unread.

NemuriXR also finds **VRChat's** OSCQuery server and reads `/avatar` — every
parameter's type and value — when it appears and ~1 s after each
`/avatar/change`. `osc_get`, `osc_send` and `param_script` look a parameter up
live (`/avatar/parameters/<name>`) when VRChat is reachable, falling back to the
last value received or sent (values NemuriXR sends are remembered, since VRChat
isn't guaranteed to echo them back).

**Fallback:** if the advertisement doesn't suit your setup, switch *Advertise
over OSCQuery* off in the Scripts tab and set a fixed UDP port, then forward
VRChat's output to it from your OSC router. Parameter types still come from
VRChat's OSCQuery.

The Scripts tab shows the input's ports, whether VRChat's OSCQuery was found,
the current avatar id, how many parameters are known and how many packets
arrived.

## Example: react to arrivals

A sketch of a presence-reacting script: track who's in the instance, and when
a stranger arrives (not a rejoin, not right after a world change) reset some
toggles — and, if you're asleep with no favourite friend around, switch to a
"quiet" state. A newer arrival cancels a run still in progress.

```lua
local GRACE_MS = 5000
local RESET = { "#ResetPulse=true", "Stage=0" }
local QUIET = { "Quiet=true" }

local users = {}          -- who's here (not you), by user id
local last_left = nil
local last_world = now()

local function friend_here()
    for id in pairs(users) do
        if is_favorite(id, "friend") then
            return true
        end
    end
    return false
end

local function react()
    if now() - last_world <= GRACE_MS then
        return
    end
    if osc_get("ReactOn", true) == true then
        param_script(RESET)
    end
    if sleep_phase() == "sleep" and not friend_here() then
        param_script(QUIET)
    end
end

on("world_changed", function(w)
    cancel("react")
    last_world = now()
    users = {}
end)

on("player_joined", function(p)
    if p.is_local or p.user_id == nil or users[p.user_id] then
        return
    end
    users[p.user_id] = true
    if last_left ~= p.user_id then
        debounce("react", 0, react)
    end
end)

on("player_left", function(p)
    if p.user_id == nil or not users[p.user_id] then
        return
    end
    users[p.user_id] = nil
    last_left = p.user_id
end)
```

A fuller version of this pattern (leaves, favourites, sleep gating, `#`
restores, cancellation) is exercised by the tests in
`crates/scripting/tests/fixture_guard.rs`.

## Development

- Runtime crate: `crates/scripting` (`cargo test -p nemurixr-scripting` at the
  workspace root), on [mlua](https://github.com/mlua-rs/mlua) with Luau built
  from its bundled sources. The desktop glue is
  `desktop/src-tauri/src/script_host.rs` (host API), `osc_input.rs` (OSC input
  + OSCQuery) and `script_vrchat.rs` (favourites / status reads).
- Config: the `scripting` section of `config.json` — `enabled` (master switch),
  `scripts` (file → on/off), `commands` (`[{ name, command }]`) and
  `osc_input` (`{ advertise, port }`).
