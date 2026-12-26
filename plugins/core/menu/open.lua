-- core: opening files, a folder, or a subtitle file, picked in the desktop's dialog.

local now = require("shared.now")
local M = {}

-- the folder of what's playing
function M.folder()
    local path = now.get("path")
    return path and path:match("^(/.*)/[^/]*$")
end

function M.files()
    shell.dialog.open({ title = "Open", at = M.folder(), many = true }, function(paths, err)
        if err then shell.log.warn("the file dialog: " .. err) end
        if paths then player.open(paths) end
    end)
end

function M.whole_folder()
    shell.dialog.open({ title = "Open Folder", at = M.folder(), folder = true }, function(path, err)
        if err then shell.log.warn("the file dialog: " .. err) end
        if path then player.open(path) end
    end)
end

local function add_file(kind, title, extensions)
    return function()
        local types = { title }
        for _, e in player.get(extensions) or {} do table.insert(types, e) end
        shell.dialog.open({ title = title, at = M.folder(), types = { types, { "All files", "*" } } }, function(path, err)
            if err then shell.log.warn("the file dialog: " .. err) end
            if path then player.add_track(kind, path) end
        end)
    end
end

M.subs = add_file("sub", "Subtitles", "sub-auto-exts")

return M
