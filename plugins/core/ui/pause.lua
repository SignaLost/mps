-- core: paused, the picture slowly dims (darkest in the corners) and a large pause sign fades in over it;
-- both fade away when it plays again. Not while nothing plays, nor while a plugin says it's in the way
-- (scrubbing, a step mode):
--
--     shell.channel("core"):send("pause_cover", { by = "mine", on = true })
--
-- "sign_cover" is the same for the sign alone: the picture stays dimmed, under a panel in the middle, say.

local claims = require("shared.claims")
local ui = shell.ui
local setting = shell.settings.get
local M = {}

local SIGN = 0.78                       -- (a little see-through)
local UNIT = 7.2                        -- a 24th of the sign at 1080 high: the bars come out about 130 tall

function M.setup()
    -- (over the picture and its subtitles, under everything plugins add above them: stuck to subs-2)
    local layer = shell.layers.add("core.pause", { above = "subs-2", stick = true })
    local dim = ui.box{ parent = layer, name = "pause.dim", position = "absolute", inset = 0, interactive = false, opacity = 0, visible = false }
    -- (two bars, 4 by 18 in 24ths of the sign, 4.8 apart)
    local function part(left) return ui.box{ position = "absolute", left = left, width = "16.667%", top = "12.5%", height = "75%", fill = "#ffffff" } end
    local bars = { part("23.333%"), part("60%") }
    local sign = ui.box{ parent = layer, name = "pause.sign", position = "absolute", interactive = false, opacity = 0, visible = false, children = bars }

    local function place()
        local h = shell.ui.height
        local size = math.round(24 * UNIT * math.clamp(h / 1080, 0.45, 1.6))
        sign:set{ width = size, height = size, left = "50%", top = "50%", margin = { -size / 2, 0, 0, -size / 2 } }
        for _, bar in bars do bar.radius = size * 1.9 / 24 end
    end
    -- darkest in the corners, a little less at the sides, lightest in the middle
    local function shade()
        local k = setting("pause_dim") / 100
        local function a(x) return string.format("#000000%02x", math.round(math.clamp(x, 0, 0.95) * 255)) end
        dim.fill = { radial = { 0.5, 0.5 }, radius = 0.75, stops = { { 0, a(k * 1.07) }, { 1, a(k * 1.32) } } }
    end

    local paused, idle, dimmed, signed = false, true, false, false
    local function show_dim(on)
        if on == dimmed then return end
        dimmed = on
        if on then
            dim.visible = setting("pause_dim") > 0
            dim:animate({ opacity = 1 }, { duration = 0.6, ease = "out" })
        else
            dim:animate({ opacity = 0 }, { duration = 0.45 }, function() if not dimmed then dim.visible = false end end)
        end
    end
    local function show_sign(on)
        if on == signed then return end
        signed = on
        if on then
            sign.visible = true
            sign:animate({ opacity = SIGN }, { duration = 0.25, ease = "out" })
        else
            sign:animate({ opacity = 0 }, { duration = 0.16 }, function() if not signed then sign.visible = false end end)
        end
    end
    local covered, sign_covered
    local function update()
        local on = paused and not idle and not covered()
        show_dim(on)
        show_sign(on and not sign_covered() and setting("pause_sign"))
    end
    covered = claims.follow("core:pause_cover", update)
    sign_covered = claims.follow("core:sign_cover", update)

    player.observe("pause", function(p) paused = p == true update() end)
    player.observe("idle-active", function(i) idle = i ~= false update() end)
    shell.ui:on("resize", place)
    shell.settings.observe("pause_dim", function(k)
        shade()
        if dimmed then dim.visible = k > 0 end
    end)
    shell.settings.observe("pause_sign", update)
    shade()
    place()
end

return M
