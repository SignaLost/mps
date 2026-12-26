-- core: the player mps ships with, kept light. The window's behaviour, the keys, opening what's dropped,
-- the desktop's menu bar, and a plain control bar. No settings window, panels or styling of its own beyond
-- a few colours: `base` builds those on top of it.

local ui = shell.ui

function plugin.load()
    require("options").setup()              -- (first: everything goes by them)
    require("playback.speed").setup()
    require("playback.playlist").setup()
    require("window").setup()

    -- text is in the system's font (no default font is registered); the icons are core's own
    ui.fonts.add{ family = "icons", file = "resources/fonts/material-icons-round.otf" }
    -- a few colours by name, for core's bar and for whatever replaces them (base's themes)
    ui.theme:set{ text = "#ffffff", controls = "#ffffff", accent = "#ffffff", progress = "#ffffff", panel = "#1d1d20" }

    require("input.keys").setup()
    require("input.pointer").setup()
    require("input.drops").setup()

    local layer = shell.layers.add("core", { above = "subs-2" })
    require("ui.bar").build(layer)
    require("ui.idle").build(layer)
    require("ui.pause").setup()

    require("playback.now_playing").setup()
    require("menu").setup()
end
