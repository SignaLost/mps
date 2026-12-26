-- core: the control bar, kept plain. A seek bar with the chapters marked, and below it previous, play and next,
-- mute and the volume, the time, the audio and subtitle tracks (each a small list), and fullscreen. It shows
-- when the pointer moves or playback pauses, and fades out while playing.
-- Its parts have names ("core:controls.play") and its rows slots ("core:controls.left"), so other plugins
-- (base) restyle it and add to it rather than drawing another. docs/CORE_PLUGIN.md lists them.

local claims = require("shared.claims")
local clock = require("shared.times").clock
local now = require("shared.now")              -- (what mpv last told: read on every change, never asked for)
local seek_drag = require("shared.seek_drag")
local ui = shell.ui
local setting = shell.settings.get
local M = {}

local shown, over = true, false       -- whether it shows; whether the pointer is on it
local open_list                       -- the track list that's open

-- a round button with an icon
local function button(name, icon, on_click)
    local glyph = ui.icon{ icon = icon, size = 26, color = "controls", interactive = false }
    local el = ui.box{
        name = name, width = 36, height = 36, radius = 18, justify = "center", align = "center", cursor = "pointer", shrink = 0,
        hover = { fill = "controls/14" }, pressed = { fill = "controls/24" }, transition = { fill = 0.1, opacity = 0.15 }, children = { glyph },
    }
    el:on("click", function() on_click() return true end)
    return el, glyph
end

-- a line to click and drag along: `changed(fraction, let_go)`. Gives the box and a function that shows a fraction.
-- The knob is the end of the filled part, so the two move as one
local function slider(name, height, changed)
    local knob = ui.box{ name = name .. ".knob", position = "absolute", right = -6, top = -4, width = 12, height = 12, radius = 6, fill = "controls", opacity = 0, interactive = false, transition = { opacity = 0.12 } }
    local played = ui.box{ name = name .. ".played", position = "absolute", left = 0, top = 0, bottom = 0, width = "0%", radius = 2, fill = "progress", interactive = false, children = { knob } }
    local line = ui.box{ name = name .. ".line", position = "absolute", left = 0, right = 0, top = (height - 4) / 2, height = 4, radius = 2, fill = "controls/28", interactive = false, children = { played } }
    local el = ui.box{ name = name, height = height, grow = 1, cursor = "pointer", children = { line } }
    local function at(e) return math.clamp(e.x / math.max(1, e.width), 0, 1) end
    el:on("enter", function() knob.opacity = 1 end)
    el:on("leave", function() if not el.is_pressed then knob.opacity = 0 end end)
    el:on("press", function(e) changed(at(e), false) return true end)
    el:on("drag", function(e) changed(at(e), false) end)
    el:on("drag_end", function(e)
        changed(at(e), true)
        if not el.is_hovered then knob.opacity = 0 end
    end)
    return el, function(f) played.width = math.clamp(f, 0, 1) * 100 .. "%" end, line
end

-- a track's name in the list: its title, its language, and how it's made
local function track_name(t)
    local parts = {}
    if t.title then table.insert(parts, t.title) end
    if t.lang then table.insert(parts, t.lang:upper()) end
    if #parts == 0 then table.insert(parts, `Track {t.id}`) end
    local made = t.codec and t.codec:upper() or nil
    if t.type == "audio" and t["demux-channel-count"] then made = `{made or ""} {t["demux-channel-count"]}ch` end
    return table.concat(parts, "  ·  "), made
end

function M.build(parent)
    ---------------------------------------------------------------- the parts

    local duration, position = 0, 0
    local seek_to, volume_to
    local seek, show_played, line = slider("controls.seek", 18, function(f, done) seek_to(f, done) end)
    local level, show_level = slider("controls.volume", 18, function(f) volume_to(f) end)
    level:set{ grow = 0, width = 84, margin = { 0, 10, 0, 4 } }
    local tip_words = ui.text{ size = 12, tabular = true, color = "controls", interactive = false }
    local tip = ui.box{ name = "controls.tip", position = "absolute", bottom = 22, left = 0, padding = { 3, 7 }, radius = 4, fill = "panel/90", opacity = 0, interactive = false, children = { tip_words } }
    seek:add(tip)

    local prev = button("controls.previous", "skip_previous", function() player.playlist.prev() end)
    local play, play_icon = button("controls.play", "play_arrow", function() player.cycle("pause") end)
    local next_ = button("controls.next", "skip_next", function() player.playlist.next() end)
    local mute, mute_icon = button("controls.mute", "volume_up", function() player.cycle("mute") end)
    local time = ui.text{ name = "controls.time", size = 14, tabular = true, color = "controls", margin = { 0, 8 }, shrink = 0 }
    local audio = button("controls.audio", "audiotrack", function() end)
    local subs, subs_icon = button("controls.subs", "subtitles", function() end)
    local full, full_icon = button("controls.fullscreen", "fullscreen", function() shell.window.fullscreen = not shell.window.fullscreen end)

    local left = ui.box{ name = "controls.left", direction = "row", align = "center", gap = 2 }
    local right = ui.box{ name = "controls.right", direction = "row", align = "center", gap = 2 }
    local shade = ui.box{
        name = "controls.shade", parent = parent, position = "absolute", left = 0, right = 0, bottom = 0, height = 150, interactive = false,
        fill = { linear = 0, stops = { { 0, "#000000b8" }, { 0.45, "#00000060" }, { 1, "#00000000" } } }, transition = { opacity = 0.2 },
    }
    local bar = ui.box{
        name = "controls", parent = parent, position = "absolute", left = 0, right = 0, bottom = 0, padding = { 0, 18, 10, 18 },
        direction = "column", push_subs = true, transition = { opacity = 0.2 },
        children = {
            ui.box{ name = "controls.top", padding = { 0, 6 }, children = { seek } },
            ui.box{ name = "controls.row", direction = "row", align = "center", children = { left, ui.box{ grow = 1 }, right } },
        },
    }
    -- (others add theirs between: shell.ui.slot("core:controls.left"):add(el, { order = 150 }))
    local slot = ui.slot("controls.left", left)
    slot:add(prev, { order = 100 })
    slot:add(play, { order = 110 })
    slot:add(next_, { order = 120 })
    slot:add(time, { order = 200 })
    slot:add(mute, { order = 300 })
    slot:add(level, { order = 310 })
    slot = ui.slot("controls.right", right)
    slot:add(audio, { order = 100 })
    slot:add(subs, { order = 110 })
    slot:add(full, { order = 900 })

    ---------------------------------------------------------------- showing and hiding

    -- The controls and the pointer go on one timer: hide_after once the pointer rests, 1.3 s more
    -- while it rests on the controls. (sent away: until the pointer moves. Paused: told by mpv, as asking it at
    -- every move would wait for it)
    local channel = shell.channel("core")
    local moved_at, idle, away, paused = 0, true, false, true
    local update                            -- (below)
    -- Others keep it up while they need it: "hold" (core:claims). "rest" while the pointer is on controls of theirs: it
    -- waits 1.3 s longer. "controls_cover": it doesn't show at all (a question over everything)
    local held = claims.follow("core:hold", function() update() end)
    local resting = claims.follow("core:rest", function() update() end)
    local covered = claims.follow("core:controls_cover", function() update() end)
    local function kept() return held() or open_list end
    local function wait() return setting("hide_after") + ((over or resting()) and 1.3 or 0) end
    local function left() return moved_at + wait() - shell.now() end
    local function want()
        if not setting("controls") or idle or covered() then return false end
        if kept() then return true end
        if away then return false end
        return paused or left() > 0
    end
    local hide_timer, cursor_hidden = nil, false
    local show_time                         -- (below)
    function update()
        local on = want()
        if on ~= shown then
            shown = on
            bar:set{ opacity = on and 1 or 0, interactive = on and true or false }
            shade.opacity = on and 1 or 0
            if on and show_time then show_time() end
            channel:send("controls", on)
        end
        local hide = not idle and not kept() and (away or not paused and left() <= 0)
        if hide ~= cursor_hidden then
            cursor_hidden = hide
            if hide then shell.cursor.hide() else shell.cursor.show() end
        end
        if hide_timer then hide_timer:cancel() hide_timer = nil end
        if not (idle or paused or away or kept()) and left() > 0 then
            hide_timer = shell.after(left() + 0.05, update)
        end
    end
    local function moment() moved_at, away = shell.now(), false update() end
    shell.pointer:on("move", moment)
    shell.pointer:on("enter", moment)
    shell.pointer:on("press", "any", moment)
    shell.pointer:on("leave", function() moved_at = 0 update() end)
    bar:on("enter", function() over = true update() end)
    bar:on("leave", function() over = false update() end)
    player.observe("idle-active", function(i) idle = i == true update() end)
    shell.settings.observe("controls", update)
    -- channel("core"):send("show", true) brings it, send("show", false) sends it away with the pointer until that moves;
    -- :on("controls", function(shown) end) tells when it comes and goes
    channel:on("show", function(on)
        if on == false then away = true else moved_at, away = shell.now(), false end
        update()
    end)
    player.observe("pause", function(p) paused = p ~= false update() end)
    -- a moment, at a change of the volume or the file (from keys too), and at a seek while the pointer's in the window
    for _, p in { "volume", "mute", "playlist-pos" } do
        local first = true
        player.observe(p, function() if first then first = false else moment() end end)
    end
    player.on("seek", function() if shell.pointer.inside then moment() end end)

    ---------------------------------------------------------------- the time, and seeking

    -- Only while it shows, and only what changed: anything set lays the interface out again, and the time is
    -- told at every frame of the video. (not when another plugin draws a bar in its place, as base does)
    local said, played
    function show_time()
        if not shown or not bar.is_shown then return end
        local now, all = clock(position), clock(duration)
        if now .. all ~= said then
            said = now .. all
            time.text = { { text = now }, { text = " / " .. all, opacity = 0.6 } }
        end
        local f = duration > 0 and math.round(position / duration * 4000) / 4000 or 0
        if f ~= played then played = f show_played(f) end
    end
    -- the chapters: a small gap in the line where each begins
    local marks = {}
    local chapters = {}
    local function show_chapters()
        for _, m in marks do m:remove() end
        marks = {}
        if duration <= 0 then return end
        for i, c in chapters do
            if i > 1 or c.time > 0.5 then
                table.insert(marks, ui.box{ name = "controls.seek.mark", parent = line, position = "absolute", top = 0, bottom = 0, width = 2, offset_x = -1, left = math.clamp(c.time / duration, 0, 1) * 100 .. "%", fill = "#000000a0", interactive = false })
            end
        end
    end
    player.observe("chapter-list", function(list) chapters = list or {} show_chapters() end)
    player.observe("duration", function(d) duration = d or 0 show_chapters() show_time() end)
    local drag = seek_drag(seek, "core.seek")
    player.observe("time-pos", function(t)
        t = t or 0
        if drag.ahead(t, position) then return end
        position = t
        show_time()
    end)

    function seek_to(f, done)
        if duration <= 0 then return end
        position = f * duration
        show_time()
        if done then drag.drop(position) else drag.to(position) end
    end
    seek:on("wheel", function(e) player.seek(e.dy > 0 and -5 or 5) return true end)

    -- the time under the pointer, and the chapter there
    seek:on("move", function(e)
        if duration <= 0 then return end
        local t = math.clamp(e.x / math.max(1, e.width), 0, 1) * duration
        local name
        for i, c in chapters do if c.time <= t then name = c.title ~= "" and c.title or `Chapter {i}` end end
        tip_words.text = name and `{clock(t)}  ·  {name}` or clock(t)
        local w = ui.measure(tip_words.text, { size = 12, tabular = true }) + 14
        tip:set{ left = math.clamp(e.x - w / 2, -6, e.width - w + 6), opacity = 1 }
    end)
    seek:on("leave", function() tip.opacity = 0 end)

    ---------------------------------------------------------------- play, the playlist, volume, fullscreen

    player.observe("pause", function(p) play_icon.icon = p and "play_arrow" or "pause" end)
    local function show_neighbours()
        local at, count = now.get("playlist-pos") or -1, now.get("playlist-count") or 0
        local round = now.get("loop-playlist")
        round = round ~= nil and round ~= false and round ~= "no" and round ~= 0
        local before, after = at > 0 or (round and count > 1), at >= 0 and at < count - 1 or (round and count > 1)
        prev:set{ opacity = before and 1 or 0.35, interactive = before and true or false }
        next_:set{ opacity = after and 1 or 0.35, interactive = after and true or false }
    end
    -- (now.get observes first: changes are told in the order they're observed, so it has the new value by then)
    for _, p in { "playlist-pos", "playlist-count", "loop-playlist" } do now.get(p) player.observe(p, show_neighbours) end

    local loudest = 100
    local function show_volume()
        local v, muted = now.get("volume") or 100, now.get("mute")
        mute_icon.icon = (muted or v <= 0) and "volume_off" or (v < 50 and "volume_down" or "volume_up")
        show_level(muted and 0 or v / loudest)
    end
    for _, p in { "volume", "mute" } do now.get(p) player.observe(p, show_volume) end
    player.observe("volume-max", function(m) loudest = m or 100 show_volume() end)
    function volume_to(f)
        player.set("volume", math.round(f * loudest))
        if now.get("mute") then player.set("mute", false) end
    end
    for _, el in { mute, level } do el:on("wheel", function(e) player.add("volume", -e.dy * 5) return true end) end
    shell.window:on("change", function(c)
        if c.fullscreen ~= nil then full_icon.icon = shell.window.fullscreen and "fullscreen_exit" or "fullscreen" end
    end)

    ---------------------------------------------------------------- the tracks: a small plain list

    local layer = shell.layers.add("core.lists", { above = "core" })
    local function list_of(kind, property, at)
        local now, rows = player.get(property), {}
        local function row(label, made, chosen, value)
            local el = ui.box{
                name = "controls.tracks.row", height = 30, padding = { 0, 12, 0, 8 }, gap = 8, align = "center", radius = 4, cursor = "pointer", focusable = true,
                hover = { fill = "controls/10" }, focused = { fill = "controls/14" },
                children = {
                    ui.icon{ icon = "check", size = 16, color = "controls", opacity = chosen and 1 or 0, interactive = false },
                    ui.text{ text = label, size = 13, weight = chosen and 600 or 400, color = "controls", max_lines = 1, ellipsis = true, max_width = 280, interactive = false },
                    made and ui.text{ text = made, size = 11, color = "controls", opacity = 0.5, interactive = false } or nil,
                },
            }
            el:on("click", function()
                player.set(property, value)
                if open_list then open_list.open = false end
                return true
            end)
            table.insert(rows, el)
        end
        if kind == "sub" then row("Off", nil, type(now) ~= "number", "no") end
        for _, t in player.get("track-list") or {} do
            if t.type == kind then
                local label, made = track_name(t)
                row(label, made, now == t.id, t.id)
            end
        end
        if #rows == 0 or (kind == "sub" and #rows == 1) then
            rows = { ui.text{ text = kind == "audio" and "No audio" or "No subtitles", size = 13, color = "controls", opacity = 0.6, margin = { 6, 12 } } }
        end
        local list = ui.popup{
            name = "controls.tracks", parent = layer, at = at, side = "top-end", at_gap = 8, edge_gap = 10, direction = "column", padding = 4, radius = 8,
            fill = "panel/96", min_width = 160, focus_keys = "arrows", closed = {}, transition = { opacity = 0.1 }, children = rows,
        }
        list:on("close", function()
            if open_list == list then open_list = nil end
            shell.after(0.2, function() list:remove() end)
            update()
        end)
        return list
    end
    local function open(kind, property, at)
        return function()
            if open_list then
                local was = open_list
                open_list = nil
                was.open = false
                was:remove()
            end
            open_list = list_of(kind, property, at)
            open_list.open = true
            update()
        end
    end
    audio:on("click", function() open("audio", "aid", audio)() return true end, { priority = 10 })
    subs:on("click", function() open("sub", "sid", subs)() return true end, { priority = 10 })
    local told = {}                                         -- (as observed: asking would wait for mpv)
    local function show_tracks()
        local a, s = 0, 0
        for _, t in told["track-list"] or {} do
            if t.type == "audio" then a += 1 elseif t.type == "sub" then s += 1 end
        end
        audio.opacity = a > 0 and 1 or 0.35
        subs.opacity = s > 0 and 1 or 0.35
        local sid = told.sid
        subs_icon.icon = (type(sid) == "number" and told["sub-visibility"] ~= false) and "subtitles" or "subtitles_off"
    end
    for _, p in { "track-list", "sid", "sub-visibility" } do player.observe(p, function(v) told[p] = v show_tracks() end) end

    update()
end

return M
