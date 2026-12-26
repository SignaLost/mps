-- core: what a folder plays, shuffling, and what happens at the end of the playlist.

local claims = require("shared.claims")
local now = require("shared.now")
local setting = shell.settings.get
local M = {}

-- Shuffled or not: mpv's "shuffle" only counts when a playlist is loaded, so whoever shuffles says so here, for all
local SHUFFLED = "user-data/shuffled"
function M.shuffled() return now.get(SHUFFLED) == true end
function M.shuffle(on)
    if on == M.shuffled() then return end
    if on then player.playlist.shuffle() else player.playlist.unshuffle() end
    now.set(SHUFFLED, on)
end

function M.setup()
    -- a folder plays its audio and video, not its subfolders
    player.set("directory-mode", "ignore")
    player.set("directory-filter-types", "video,audio")
    -- (started shuffled: mpv's option says so then)
    if player.get("shuffle") == true then now.set(SHUFFLED, true) end

    local played = false
    player.on("file-loaded", function() played = true end)
    player.observe("idle-active", function(i) if i and played and setting("quit_when_done") then shell.quit() end end)
    -- (not quitting, the last file stays on its last frame, paused, rather than leave an empty window. "stay_at_end": any
    -- file does, while a plugin asks for it. mpv's keep-open is set here only)
    local staying
    local function keep_open() player.set("keep-open", staying and staying() and "always" or setting("quit_when_done") and "no" or "yes") end
    staying = claims.follow("core:stay_at_end", keep_open)
    shell.settings.observe("quit_when_done", keep_open)
end

return M
