-- core: seeking by dragging along a bar, for any plugin that draws one (require("core:seek_drag")): quickly along
-- keyframes meanwhile, one seek at a time (mpv can't follow every move, and everything that asks it something would
-- wait behind them), then exactly where it's let go. The pause sign keeps away while the picture is looked for.
--
--     local drag = require("core:seek_drag")(el, "myplugin.seek")      -- el: what's dragged on
--     drag.to(seconds)            -- the pointer is there
--     drag.drop(seconds)          -- let go there
--     drag.ahead(t, shown)        -- whether to go on showing `shown`, not the time mpv tells (t): during a drag, and
--                                 -- until mpv is where it was let go, as on the way it goes from keyframe to keyframe

local claims = require("shared.claims")

return function(el, by)
    local cover = claims.make(by, { "core:pause_cover" })
    local asked, newer              -- when mpv was sent somewhere, until it's there; where the pointer went since
    local dropped = -1
    local drag = {}

    local function go(t)
        if asked and shell.now() - asked < 0.5 then newer = t return end
        asked, newer = shell.now(), nil
        player.seek(t, "absolute", "keyframes")
    end
    player.on("playback-restart", function()
        asked = nil
        if newer and el.is_pressed then go(newer) end
    end)

    function drag.to(t)
        cover(true)
        go(t)
    end
    function drag.drop(t)
        cover(false)
        newer = nil
        player.seek(t, "absolute", "exact")
        dropped = shell.now()
    end
    function drag.ahead(t, shown) return el.is_pressed or shell.now() - dropped < 0.5 and math.abs(t - shown) > 1 end
    return drag
end
