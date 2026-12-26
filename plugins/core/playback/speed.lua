-- core: how fast it plays: the speeds to choose from, going from one to the next, and the one each run starts at.

local now = require("shared.now")
local M = {}

-- to the next faster (1) or slower (-1) of these, or normal (0). Gives the speed it's at then
local SPEEDS = { 0.5, 0.75, 1, 1.25, 1.5, 1.75, 2 }
M.SPEEDS = SPEEDS
function M.step(way)
    local at, to = now.get("speed") or 1, if way == 0 then 1 else nil
    for _, v in SPEEDS do
        if way > 0 and v > at + 0.001 then to = to or v elseif way < 0 and v < at - 0.001 then to = v end
    end
    if to then now.set("speed", to) end
    return to or at
end

M.CHOICES = {}                      -- { label, speed }
for _, v in SPEEDS do table.insert(M.CHOICES, { if v == 1 then "Normal" else string.format("%g×", v), v }) end

-- The speed each run starts at. Until it's chosen here it's mpv's own (config.toml's, if that has one), and it's only set
-- as mps starts: mpv keeps a speed from file to file, so one chosen while watching stays
local START_SPEED = "user-data/start-speed"     -- (mpv's own, kept for when core is loaded again)

-- mpv's own, and what to choose from for the setting
function M.start_choices()
    if player.get(START_SPEED) == nil then player.set(START_SPEED, player.get("speed") or 1) end
    local own = player.get(START_SPEED)
    local choices, known = table.clone(M.CHOICES), false
    for _, c in choices do known = known or math.abs(c[2] - own) < 0.001 end
    if not known then table.insert(choices, 1, { "From config.toml", own }) end
    return own, choices
end

function M.setup()
    local start = shell.settings.get("start_speed")
    if not shell.window.shown and start ~= player.get("speed") then player.set("speed", start) end
end

return M
