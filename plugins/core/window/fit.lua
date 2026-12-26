-- core: the window's size.

local setting = shell.settings.get
local M = {}

-- The floating size comes from what's playing, until the user resizes the window themselves; from then on
-- theirs is kept for the rest of the session. The app applies it whenever the window floats.
local IMAGE_MIN = 480       -- an image (album art, a photo) is shown at least this big
local fit_size, user_size

local function apply_size()
    local size = user_size or fit_size
    if size then shell.window.floating_size = size end
end

-- one video pixel per screen pixel, shrunk to fit the screen; images enlarged to at least IMAGE_MIN
local video_track, last_vp                  -- (as observed)
local function fit_to_video(vp)
    last_vp = vp
    if not vp or not vp.dw or not setting("fit_video") then return end
    local w = shell.window
    local vw, vh = vp.dw / w.scale, vp.dh / w.scale
    if (vp.rotate or 0) % 180 == 90 then vw, vh = vh, vw end
    local k = 1
    local track = video_track
    if track and track.image then k = math.max(1, IMAGE_MIN / vw, IMAGE_MIN / vh) end
    local rw, rh = w.bounds_width or w.screen_width, w.bounds_height or w.screen_height
    if rw and rh then
        local m = setting("fit_max") / 100
        k = math.min(k, rw * m / vw, rh * m / vh)
    end
    fit_size = { math.floor(vw * k + 0.5), math.floor(vh * k + 0.5) }
    apply_size()
end

local function window_changed(changed)
    local w = shell.window
    if w.resizing and not (w.maximized or w.fullscreen or w.tiled) and (changed.width or changed.height) then
        user_size = { w.width, w.height }
        apply_size()
    end
    -- (the free area changed, as when the menu bar comes in the window after the first fit)
    if changed.bounds then fit_to_video(last_vp) end
end

function M.setup()
    -- (the track first: a new video changes both, and they're told in the order they're observed)
    player.observe("current-tracks/video", function(t) video_track = t end)
    player.observe("video-params", fit_to_video)
    for _, key in { "fit_video", "fit_max" } do shell.settings.observe(key, function() fit_to_video(last_vp) end) end
    shell.window:on("change", window_changed)
end

return M
