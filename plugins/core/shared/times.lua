-- core: times as words, for any plugin (require("core:times")).

local M = {}

-- "1:23" or "1:01:23"; with `like` (seconds), with as many digits as that has: clock(25, 1388) is "00:25", as 23:08 is long
function M.clock(s, like)
    if not s or s ~= s then s = 0 end
    s = math.max(0, math.floor(s))
    like = like and like == like and math.max(s, math.floor(like)) or s
    local h, m, sec = s // 3600, s // 60 % 60, s % 60
    if like >= 3600 then return string.format(like >= 36000 and "%02d:%02d:%02d" or "%d:%02d:%02d", h, m, sec) end
    return string.format(like >= 600 and "%02d:%02d" or "%d:%02d", m, sec)
end

-- to the thousandth, where there's something after the second: "1:59.052", "1:02:03"
function M.exact(s)
    local ms = math.round(math.max(0, s or 0) * 1000)
    local text = M.clock(ms // 1000)
    return ms % 1000 > 0 and text .. (string.format(".%03d", ms % 1000):gsub("0+$", "")) or text
end

-- how much is left: "12 min left", "1 h 5 min left"
function M.left(s)
    local min = math.round(s / 60)
    if min < 1 then return "Less than a minute left" end
    if min < 60 then return min .. " min left" end
    return min % 60 == 0 and min // 60 .. " h left" or string.format("%d h %d min left", min // 60, min % 60)
end

return M
