-- core: the player's properties as mpv last told of them, for what runs often (menu functions, the bar's items).
-- player.get waits for mpv, 2-8 ms a call while a file loads; this observes a property the first time it's asked
-- for and keeps what it hears. A change also has the menu bar read again, as it no longer sees these reads.
--
--     local now = require("core:now")
--     now.get("pause")
--     now.set("panscan", 1)        -- player.set, and the next get asks mpv once: what it made of the value
--
-- mpv tells of changes after the event that caused them, but before a hook (mpv 0.42: client.c, loadfile.c). From the
-- on_load hook on, path and the playlist are the new file's; in "start-file" path is still the last file's. What
-- comes with the file (duration, chapter-list) isn't here yet in on_load, on_preloaded or "file-loaded": ask
-- player.get there, or wait for the change.
-- Each plugin that requires this has a copy of its own.

local M = {}
local values, known = {}, {}

function M.get(name)
    if known[name] == nil then
        player.observe(name, function(v)
            values[name], known[name] = v, true
            shell.menu.update()
        end)
        known[name] = false
    end
    if not known[name] then values[name], known[name] = player.get(name), true end
    return values[name]
end

function M.set(name, value)
    player.set(name, value)
    if known[name] then known[name] = false end
end

return M
