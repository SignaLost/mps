-- core: lists for menus, and what's in them does, for any plugin (require("core:menu")). docs/CORE_PLUGIN.md lists them.

local clock = require("shared.times").clock
local now = require("shared.now")       -- (what mpv last told: the bar reads these on every change)
local open = require("menu.open")
local playlist = require("playback.playlist")
local speed = require("playback.speed")
local M = {}

M.open_files, M.open_folder, M.add_subs = open.files, open.whole_folder, open.subs
M.shuffle, M.shuffled = playlist.shuffle, playlist.shuffled
M.speed, M.SPEEDS, M.SPEED_CHOICES = speed.step, speed.SPEEDS, speed.CHOICES

local function is_on(property) return function() return now.get(property) == true end end
local function is_off(property) return function() return now.get(property) == false end end

-- whether a choice { label, value, what mpv gives for it if that's another } is the property's value `at` (numbers near enough)
function M.matches(choice, at)
    local value = if choice[3] ~= nil then choice[3] else choice[2]
    return at == value or (type(at) == "number" and type(value) == "number" and math.abs(at - value) < 0.001)
end

-- one of several values of a property: choices as for M.matches
function M.choice(property, values)
    return function()
        local at, items = now.get(property), {}
        for _, v in values do
            table.insert(items, { v[1], radio = M.matches(v, at), action = function() now.set(property, v[2]) end })
        end
        return items
    end
end

-- the tracks of a kind ("audio", "sub"), and one for none
function M.tracks(kind, property)
    return function()
        local on, items = now.get(property), {}
        for _, t in now.get("track-list") or {} do
            if t.type == kind then
                local name = {}
                if t.lang then table.insert(name, t.lang:upper()) end
                if t.title then table.insert(name, t.title) end
                table.insert(items, { #name > 0 and table.concat(name, "  ·  ") or `Track {t.id}`, radio = on == t.id, action = function() now.set(property, t.id) end })
            end
        end
        if #items == 0 then return { { kind == "audio" and "No Audio" or "No Subtitles" } } end
        table.insert(items, 1, { "Off", radio = type(on) ~= "number", action = function() now.set(property, "no") end })
        return items
    end
end

function M.chapters()
    local at, items = now.get("chapter"), {}
    for i, c in now.get("chapter-list") or {} do
        local title = c.title and c.title ~= "" and c.title or `Chapter {i}`
        table.insert(items, { `{title}   {clock(c.time)}`, radio = at == i - 1, action = function() now.set("chapter", i - 1) end })
    end
    return items
end

function M.loops()
    local file, list = now.get("loop-file"), now.get("loop-playlist")
    local function set(f, l) return function() now.set("loop-file", f) now.set("loop-playlist", l) end end
    return {
        { "Off", radio = not file and not list, action = set("no", "no") },
        { "File", radio = file and true or false, action = set("inf", "no") },
        { "Playlist", radio = not file and list and true or false, action = set("no", "inf") },
    }
end

-- the submenus of Media, made from lists of tracks (as `tracks` gives them), so another plugin can give its own.
-- (Actions by core's names: they're looked up in the plugin that gives the items)
function M.audio(tracks)
    return function()
        local items = tracks()
        table.insert(items, "-")
        table.insert(items, { "Mute", checked = is_on("mute"), action = "core:mute" })
        table.insert(items, { "Raise Volume", action = "core:volume.up" })
        table.insert(items, { "Lower Volume", action = "core:volume.down" })
        return items
    end
end
function M.subs(first, second)
    return {
        { "Track 1", items = first },
        { "Track 2", items = second },
        "-",
        { "Hide", checked = is_off("sub-visibility"), action = "core:subs" },
        { "Size", items = { { "Larger", action = "core:subs.larger" }, { "Smaller", action = "core:subs.smaller" } } },
        { "Delay", items = { { "−0.1 s", action = "core:subs.earlier" }, { "+0.1 s", action = "core:subs.later" } } },
        "-",
        { "Add File…", action = M.add_subs },
    }
end

-- the aspect ratios to choose from: { label, value, what mpv gives for it if that's another }
M.ASPECTS = { { "Auto", "no", -2 }, { "16:9", 16 / 9 }, { "4:3", 4 / 3 }, { "2.39:1", 2.39 } }
M.speeds = M.choice("speed", M.SPEED_CHOICES)

return M
