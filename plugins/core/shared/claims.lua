-- core: what others ask for over a channel for as long as they need it (the controls to stay, the pause screen to keep
-- away), each under a name of its own: { by = "mine", on = true }, until on = false. For any plugin (require("core:claims")):
--
--     local claims = require("core:claims")
--     local claim = claims.make("myplugin.panel", { "core:hold", "core:pause_cover" })     -- "channel:what", all at once
--     claim(true)  claim(false)
--
--     local covered = claims.follow("core:pause_cover", function(on) end)     -- called at every claim: does anyone?
--     if covered() then ... end
--
-- When a plugin came or went, those still there claim again, so what one that was turned off had claimed is over.

local M = {}

local function split(name)
    local channel, what = name:match("^([^:]+):(.+)$")
    return shell.channel(channel), what
end

function M.make(by, names)
    local on = false
    local function tell()
        for _, name in names do
            local channel, what = split(name)
            channel:send(what, { by = by, on = on, again = true })
        end
    end
    shell.on("plugins", function() shell.after(0, function() if on then tell() end end) end)
    return function(now)
        on = now and true or false
        tell()
    end
end

function M.follow(name, changed)
    local claimed = {}
    local function any() return next(claimed) ~= nil end
    local channel, what = split(name)
    channel:on(what, function(c)
        if type(c) ~= "table" or c.by == nil then return end
        claimed[tostring(c.by)] = c.on and { again = c.again } or nil
        if changed then changed(any()) end
    end)
    -- (one that was sent without this module stays: it isn't said again)
    shell.on("plugins", function()
        for by, c in claimed do if c.again then claimed[by] = nil end end
        shell.after(0.1, function() if changed then changed(any()) end end)
    end)
    return any
end

return M
