-- core: the window: its title, whether it opens maximized or in fullscreen, its size (fit), keeping the screen on (awake).

local setting = shell.settings.get
local M = {}

local function restore_window()
    local saved = setting("window")
    -- (only as mps starts: turned on later, core leaves the window as it is)
    if not saved or not setting("restore_state") or shell.window.shown then return end
    shell.window.maximized = saved.maximized == true
    shell.window.fullscreen = saved.fullscreen == true
end

-- (only the state is kept between runs; sizes never are)
local function save_window()
    shell.settings.set("window", { maximized = shell.window.maximized, fullscreen = shell.window.fullscreen })
end

function M.toggle_fullscreen() shell.window.fullscreen = not shell.window.fullscreen end

function M.setup()
    restore_window()
    player.observe("media-title", function(t) shell.window.title = t and (t .. " - mps") or "mps" end)
    require("window.fit").setup()
    require("window.awake").setup()
    shell.on("quit", save_window)
end

return M
