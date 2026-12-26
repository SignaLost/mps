-- core: long work a little at a time, so nothing waits for it (require("core:steps")):
--
--     local steps = require("core:steps")
--     steps.run({ steps.each(files, look_at), function() sort() return true end }, function() ... end)
--
-- Each of the list is called over and over until it gives true, then the next; the function at the end once all are through.

local M = {}

M.LONGEST = 0.004               -- seconds at a time: everything else waits meanwhile

function M.run(todo, done)
    local at = 1
    local function step()
        local stop = shell.now() + M.LONGEST
        while shell.now() < stop do
            if not todo[at] then return done() end
            if todo[at]() then at += 1 end
        end
        shell.after(0, step)
    end
    step()
end

-- fn for each in a list, as such a step. (The list may still be empty when this is called, and be filled by a step before it)
function M.each(list, fn)
    local i = 0
    return function()
        i += 1
        if list[i] == nil then return true end
        fn(list[i])
        return false
    end
end

return M
