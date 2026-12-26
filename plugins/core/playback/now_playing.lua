-- core: what plays, for the desktop's media controls and the media keys (shell.now_playing): the file's own title and
-- tags, how far it is, and what the buttons do. A plugin that knows more (a show, an album) sets its own over these.

local M = {}

function M.setup()
    local now = shell.now_playing
    local paused, idle, still = false, true, false
    local function state() now.state = if idle or still then nil elseif paused then "paused" else "playing" end

    -- The place goes on by itself there, so it's told only where that changes: after a seek, a pause, another speed, a wait
    -- for the network. mpv may tell of the new place after what changed it: then that counts
    local at, stale = nil, false
    local function moved()
        now.position, stale = at, true
    end
    player.observe("time-pos", function(t)
        at = t
        if stale and t then now.position, stale = t, false end
    end)
    player.on("start-file", function() at, now.position = nil, nil end)
    player.on("playback-restart", moved)
    player.observe("paused-for-cache", moved)
    player.observe("speed", function(v) now.speed = v moved() end)
    player.observe("pause", function(p) paused = p state() moved() end)
    player.observe("idle-active", function(i) idle = i state() end)
    -- (a photo doesn't play; a cover comes with a song)
    player.observe("current-tracks/video", function(t) still = t ~= nil and t.image and not t.albumart state() end)

    player.observe("media-title", function(t) now.title = t end)
    player.observe("metadata", function(tags)
        local own = {}
        for k, v in tags or {} do own[k:lower()] = v end
        now.artist, now.album = own.artist or own.album_artist, own.album
    end)
    player.observe("duration", function(d) now.length = d end)
    player.observe("seekable", function(s) now.can_seek = s == true end)
    player.observe("volume", function(v) now.volume = v end)

    local entry, count, round = 0, 0, false
    local function beside()
        now.can_next = entry < count or round and count > 1
        now.can_previous = entry > 1 or round and count > 1
    end
    player.observe("playlist-pos-1", function(v) entry = v or 0 beside() end)
    player.observe("playlist-count", function(v) count = v or 0 beside() end)
    player.observe("loop-playlist", function(v) round = v ~= nil and v ~= false and v ~= "no" beside() end)

    now:on("play", function() player.set("pause", false) end)
    now:on("pause", function() player.set("pause", true) end)
    now:on("stop", function() player.stop() end)
    now:on("next", function() player.playlist.next() end)
    now:on("previous", function() player.playlist.prev() end)
    now:on("seek", function(t) player.seek(t, "absolute", "exact") end)
    now:on("volume", function(v) player.set("volume", math.min(v, 100)) end)
    now:on("speed", function(v) player.set("speed", v) end)
end

return M
