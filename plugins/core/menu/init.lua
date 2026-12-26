-- core: what's in the menu bar, which the desktop draws (in the window too, where the desktop doesn't
-- show it: mps draws it as Qt or GTK). Other plugins add to it, and replace parts by name; the numbers
-- leave room for theirs. base adds Settings, and the menu for a right click.

local lists = require("menu.lists")
local now = require("shared.now")       -- (what mpv last told: the bar reads these on every change)
local open = require("menu.open")
local M = {}

function M.setup()
    shell.settings.observe("menu_bar", shell.menu.in_window)

    local add_menu = shell.menu.add
    local function playing() return not now.get("idle-active") end
    local function several() return (now.get("playlist-count") or 0) > 1 end

    add_menu("File", {
        { "Open…", action = "open" },
        { "Open Folder…", action = open.whole_folder },
        { "Show in Folder", enabled = function() return open.folder() ~= nil end, action = function() shell.open(now.get("path"), { reveal = true }) end },
    }, { order = 100, name = "file" })
    -- every plugin in the plugins folder, on or off: turning one on or off is done at once
    add_menu("File", { { "Plugins", items = function()
        local items = {}
        for _, p in shell.plugins.list() do
            local label = p.name
            local on = p.state ~= "disabled"
            if p.state == "error" or (p.state == "loaded" and p.errors > 0) then
                label ..= "  (Error)"
            elseif p.state == "not_loaded" then
                label ..= "  (Not Loaded)"
            elseif not on and not p.can_enable then
                -- (what it needs isn't running: it can't be turned on yet)
                label ..= #p.needs > 0 and `  (Needs {table.concat(p.needs, ", ")})` or "  (Can't Load)"
            end
            -- (a label that's a function keeps it the same item while what it says changes)
            -- (core can't turn itself off: there'd be no menu to turn it on again)
            table.insert(items, { function() return label end, checked = on, enabled = if on then p.can_disable else p.can_enable, action = function()
                if on then shell.plugins.disable(p.folder) else shell.plugins.enable(p.folder) end
            end })
        end
        if #items == 0 then return { { "No Plugins" } } end
        return items
    end } }, { order = 185, name = "plugins", line = false })
    add_menu("File", { { "Quit", action = "quit", always = true } }, { order = 190, name = "quit" })

    add_menu("Playback", {
        { function() return now.get("pause") and "Play" or "Pause" end, enabled = playing, action = "pause" },
        { "Next", enabled = several, action = "next" },
        { "Previous", enabled = several, action = "previous" },
    }, { order = 200, name = "playback" })
    add_menu("Playback", function()
        local items = {
            { "Speed", items = lists.speeds },
            { "Shuffle", checked = lists.shuffled, enabled = several, action = function() lists.shuffle(not lists.shuffled()) end },
            { "Loop", items = lists.loops },
        }
        if #(now.get("chapter-list") or {}) > 0 then table.insert(items, 1, { "Chapters", items = lists.chapters }) end
        return items
    end, { order = 220, name = "playback.more" })

    -- audio, subtitles and video. (No "&" in a title: Plasma's Global Menu shows it doubled)
    add_menu("Media", { { "Audio", items = lists.audio(lists.tracks("audio", "aid")) } }, { order = 300, name = "audio" })
    add_menu("Media", { { "Subtitles", items = lists.subs(lists.tracks("sub", "sid"), lists.tracks("sub", "secondary-sid")) } }, { order = 310, name = "subs", line = false })
    add_menu("Media", { { "Video", items = {
        { "Aspect Ratio", items = lists.choice("video-aspect-override", lists.ASPECTS) },
        { "Fill Window", checked = function() return now.get("panscan") == 1 end, action = function() now.set("panscan", now.get("panscan") == 1 and 0 or 1) end },
        { "Rotate", items = lists.choice("video-rotate", { { "0°", 0 }, { "90°", 90 }, { "180°", 180 }, { "270°", 270 } }) },
        { "Deinterlace", items = lists.choice("deinterlace", { { "Auto", "auto" }, { "On", "yes", true }, { "Off", "no", false } }) },
        "-",
        { "Screenshot", action = "screenshot" },
        { "Show Subtitles", checked = function() return shell.settings.get("screenshot_subs") end, action = function()
            shell.settings.set("screenshot_subs", not shell.settings.get("screenshot_subs"))
        end },
    } } }, { order = 320, name = "video", line = false })
end

return M
