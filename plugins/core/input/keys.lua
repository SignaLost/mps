-- core: the keys, and what they do. Other plugins' menus can use these by name ("core:mute").

local open = require("menu.open")
local speed = require("playback.speed")
local window = require("window")
local setting = shell.settings.get
local M = {}

local function seek(s) player.seek(s) end

local VOLUME_STEP = 5           -- (keys and the wheel)
function M.volume(d) player.add("volume", d * VOLUME_STEP) end

function M.setup()
    local add = shell.keys.add
    add("Playback", {
        { "Play/Pause", "pause", { "Space", "k", "p", "MediaPlayPause" }, action = function() player.cycle("pause") end },
        { "Pause", "pause.on", "MediaPause", action = function() player.set("pause", true) end },
        { "Skip Forward", "forward", { "Right", "l" }, action = function() seek(setting("seek_step")) end, repeats = true },
        { "Skip Back", "back", { "Left", "j" }, action = function() seek(-setting("seek_step")) end, repeats = true },
        { "Skip Forward 1 s", "forward.little", "Shift+Right", action = function() seek(1) end, repeats = true },
        { "Skip Back 1 s", "back.little", "Shift+Left", action = function() seek(-1) end, repeats = true },
        { "Skip Forward 1 min", "forward.far", "Ctrl+Right", action = function() seek(60) end, repeats = true },
        { "Skip Back 1 min", "back.far", "Ctrl+Left", action = function() seek(-60) end, repeats = true },
        { "Next Chapter", "chapter.next", "PageUp", action = function() player.add("chapter", 1) end },
        { "Previous Chapter", "chapter.previous", "PageDown", action = function() player.add("chapter", -1) end },
        { "Next Frame", "frame.next", ".", action = function() player.frame_step() end, repeats = true },
        { "Previous Frame", "frame.previous", ",", action = function() player.frame_step(-1) end, repeats = true },
        { "Speed Up", "speed.up", "]", action = function() speed.step(1) end },
        { "Slow Down", "speed.down", "[", action = function() speed.step(-1) end },
        { "Normal Speed", "speed.normal", "Backspace", action = function() speed.step(0) end },
        { "Next", "next", { "Enter", "MediaNext" }, action = function() player.playlist.next() end },
        { "Previous", "previous", "MediaPrev", action = function() player.playlist.prev() end },
    }, { order = 100 })
    add("Sound", {
        { "Raise Volume", "volume.up", { "Up", "0", "VolumeUp" }, action = function() M.volume(1) end, repeats = true },
        { "Lower Volume", "volume.down", { "Down", "9", "VolumeDown" }, action = function() M.volume(-1) end, repeats = true },
        { "Mute", "mute", { "m", "VolumeMute" }, action = function() player.cycle("mute") end },
        { "Next Audio Track", "audio.next", "#", action = function() player.cycle("aid") end },
    }, { order = 200 })
    add("Subtitles", {
        { "Show/Hide", "subs", "V", action = function() player.cycle("sub-visibility") end },
        { "Next Track", "subs.next", "S", action = function() player.cycle("sid") end },
        { "Larger", "subs.larger", nil, action = function() player.add("sub-scale", 0.1) end, repeats = true },
        { "Smaller", "subs.smaller", nil, action = function() player.add("sub-scale", -0.1) end, repeats = true },
        { "Delay −0.1 s", "subs.earlier", "z", action = function() player.add("sub-delay", -0.1) end, repeats = true },
        { "Delay +0.1 s", "subs.later", "Z", action = function() player.add("sub-delay", 0.1) end, repeats = true },
    }, { order = 300 })
    add("Window", {
        { "Fullscreen", "fullscreen", "f", action = window.toggle_fullscreen },
        { "Exit Fullscreen", "fullscreen.leave", "Escape", action = function() shell.window.fullscreen = false end },
        { "Keep on Top", "on_top", "T", action = function() shell.window.on_top = not shell.window.on_top end },
        { "Screenshot", "screenshot", "Ctrl+s", action = function() player.screenshot(if setting("screenshot_subs") then "subs" else "video") end },
        { "Open", "open", "Ctrl+o", action = open.files },
        { "Quit", "quit", "q", action = shell.quit },
    }, { order = 900 })
end

return M
