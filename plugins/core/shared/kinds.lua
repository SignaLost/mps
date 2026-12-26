-- core: whether a file is a video or audio, by its extension (require("core:kinds")): mpv's own lists (video-exts, audio-exts), and
-- what's missing there: audiobooks, and other names for AIFF, ALAC and Core Audio. An .ogm is mostly video.
--
--     kinds.of(path)           "video", "audio", or nil for anything else

local M = {}

local MORE = { m4b = "audio", aif = "audio", alac = "audio", caf = "audio", ogm = "video" }

local kinds
function M.of(path)
    if not kinds then
        kinds = {}
        for _, e in player.get("audio-exts") or {} do kinds[e] = "audio" end
        for _, e in player.get("video-exts") or {} do kinds[e] = "video" end
        for e, kind in MORE do kinds[e] = kind end
    end
    local ext = path:match("%.(%w+)$")
    return ext and kinds[ext:lower()] or nil
end

return M
