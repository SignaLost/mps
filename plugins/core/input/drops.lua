-- core: what's dropped on the window.

local M = {}

-- Subtitles are added to what plays; anything else is opened, as mpv's option drag-and-drop says (config.toml:
-- auto/replace, append or insert-next). A folder plays its audio and video, without what's in its subfolders
-- (playback/playlist.lua); a playlist file plays its list.
local function dropped(e)
    local how = player.get("drag-and-drop")
    if e.over_ui or not how then return end
    local items = table.clone(e.paths)
    table.move(e.urls, 1, #e.urls, #items + 1, items)
    local address = (e.text or ""):match("^%s*(%a[%w+.-]*://%S+)%s*$")
    if address then table.insert(items, address) end
    if #items == 0 then return end

    local subs = not player.get("idle-active")
    for _, item in items do
        local ext = item:match("%.([^./]+)$")
        subs = subs and ext ~= nil and table.find(player.get("sub-auto-exts"), ext:lower()) ~= nil
    end
    if subs then
        for i, item in items do player.add_track("sub", item, i == 1 and "select" or "auto") end
    elseif how == "append" then
        player.open(items, "append-play")
    elseif how == "insert-next" then
        player.open(items, "insert-next-play")
    else
        player.open(items)
    end
end

function M.setup() shell.window:on("drop", dropped) end

return M
