-- core: the mouse on the video: a click pauses or plays, a double click toggles fullscreen, the wheel changes the volume.
-- The click waits until it can't become a double one, so going fullscreen doesn't stutter.

local keys = require("input.keys")
local window = require("window")
local setting = shell.settings.get
local M = {}

function M.setup()
    local double_click = (player.get("input-doubleclick-time") or 300) / 1000
    local pressed, click = 0, nil
    shell.pointer:on("press", function() pressed = shell.now() end)
    shell.pointer:on("click", function()
        if click then click:cancel() end
        if setting("click") == "none" then return end
        local wait = setting("double_click") == "none" and 0 or math.max(0, pressed + double_click - shell.now())
        click = shell.after(wait, function()
            click = nil
            player.cycle("pause")
        end)
    end)
    shell.pointer:on("double_click", function()
        if click then click:cancel() end
        click = nil
        if setting("double_click") == "fullscreen" then window.toggle_fullscreen() end
    end)
    shell.pointer:on("scroll", function(e)
        local what = setting("wheel")
        if e.over_ui or what == "none" then return end
        if what == "seek" then player.seek(-e.dy * 5) else keys.volume(-e.dy) end
    end)
end

return M
