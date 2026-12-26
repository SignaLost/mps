-- core: its settings, for whichever plugin shows them (base's window does).

local speed = require("playback.speed")
local S = shell.settings
local M = {}

function M.setup()
    local own, speeds = speed.start_choices()
    S.add("Playback", {
        { "Default speed", "start_speed", own, choices = speeds, words = "start faster slower rate" },
        { "Skip step", "seek_step", 10, choices = { { "5 s", 5 }, { "10 s", 10 }, { "30 s", 30 } }, words = "arrow keys seek jump" },
        { "Keep screen on", "keep_awake", true, words = "sleep blank idle" },
        { "Quit when done", "quit_when_done", false, words = "close exit end playlist" },
    }, { title = "Playback", order = 100, icon = "play_circle" })
    S.add("Interface/Controls", {
        { "Show controls", "controls", true },
        { "Auto-hide", "hide_after", 2.2, range = { 0.5, 10 }, step = 0.1, unit = "s", words = "hide controls cursor mouse" },
        { "Dim when paused", "pause_dim", 60, range = { 0, 90 }, step = 5, unit = "%", zero = "Off", words = "darken pause" },
        { "Pause icon", "pause_sign", true, words = "icon sign pause" },
    }, { title = "Controls", order = 500, icon = "dashboard" })
    S.add("Interface/Mouse", {
        { "Click", "click", "pause", choices = { { "Play/Pause", "pause" }, { "Nothing", "none" } } },
        { "Double-click", "double_click", "fullscreen", choices = { { "Fullscreen", "fullscreen" }, { "Nothing", "none" } } },
        { "Wheel", "wheel", "volume", choices = { { "Volume", "volume" }, { "Seek", "seek" }, { "Nothing", "none" } }, words = "scroll" },
    }, { title = "Mouse", order = 510 })
    S.add("Interface/Window", {
        { "Restore window", "restore_state", true, words = "remember maximized fullscreen" },
        { "Fit to video", "fit_video", true, words = "size resize" },
        { "Max size", "fit_max", 90, range = { 30, 100 }, step = 5, unit = "%", shown = function() return S.get("fit_video") end },
        { "Menu bar", "menu_bar", true, about = "If the desktop has none" },
    }, { title = "Window", order = 520 })
    S.add("Picture", {
        { "Show subtitles", "screenshot_subs", true, words = "screenshot" },
    }, { title = "Screenshots", order = 290, icon = "image" })
    -- (the menu bar's tick goes by it: mps doesn't watch a plugin's settings for the bar)
    S.observe("screenshot_subs", function() shell.menu.update() end)
end

return M
