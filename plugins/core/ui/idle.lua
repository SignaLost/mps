-- core: while nothing plays, what to do: drop something, or open it. Plain, as the rest; base has its own in its place.

local open = require("menu.open")
local ui = shell.ui
local M = {}

local function button(name, label, on_click)
    local el = ui.box{
        name = name, padding = { 9, 18 }, radius = 8, cursor = "pointer", fill = "controls/14",
        hover = { fill = "controls/24" }, pressed = { fill = "controls/34" }, transition = { fill = 0.1 },
        children = { ui.text{ text = label, size = 15, color = "controls", interactive = false } },
    }
    el:on("click", function() on_click() return true end)
    return el
end

function M.build(parent)
    local screen = ui.box{
        name = "idle", parent = parent, position = "absolute", inset = 0, direction = "column", align = "center", justify = "center", gap = 18,
        visible = false,
        children = {
            ui.text{ text = "Drop files here", size = 20, color = "controls", opacity = 0.8, interactive = false },
            ui.box{ direction = "row", gap = 10, children = {
                button("idle.open", "Open", open.files),
                button("idle.open_folder", "Open Folder", open.whole_folder),
            } },
        },
    }
    player.observe("idle-active", function(i) screen.visible = i == true end)
end

return M
