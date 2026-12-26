-- core: the screen stays on while a video plays (not for music with a cover, or a picture: nothing moves).

local setting = shell.settings.get
local M = {}

function M.setup()
    local paused, idle, moving = true, true, false
    local function stay_awake() shell.window.keep_awake = setting("keep_awake") and moving and not paused and not idle end
    player.observe("pause", function(p) paused = p stay_awake() end)
    player.observe("idle-active", function(i) idle = i stay_awake() end)
    player.observe("current-tracks/video", function(t)
        moving = t ~= nil and not t.image and not t.albumart
        stay_awake()
    end)
    shell.settings.observe("keep_awake", stay_awake)
end

return M
