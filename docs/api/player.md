# mpv Player Control (`player`)

Playback, properties, events, hooks, tracks, the playlist and raw commands of mpv.

`player` doesn't rename mpv's properties and commands: [mpv's manual](https://mpv.io/manual/stable/) says what there is. Shaders for the video (`player.shaders`) are in [Shaders](shaders.md#video-shaders-playershaders).

Back to [API Reference](../API.md).

---

## Contents

- [Properties](#properties-get-set-observe-add-cycle)
- [Playback & Seeking](#playback--seeking)
- [Opening Media & Adding Tracks](#opening-media--adding-tracks)
- [Playlist](#playlist-playerplaylist)
- [Title & Chapters](#title--chapters)
- [Events & Hooks](#events--hooks-on-hook)
- [Raw Commands](#raw-commands-command-command_async)

**Results**: the calls that change something return `true`, or `false` and a text saying why not. A wrong kind of argument is a Lua error.

---

## Properties (`get`, `set`, `observe`, `add`, `cycle`)

```lua
local pos      = player.get("time-pos")     -- a number, or nil when nothing plays
local paused   = player.get("pause")        -- true or false
local tracks   = player.get("track-list")   -- a list of tables

player.set("volume", 85)
player.add("volume", 5)                     -- 5 more; -5: 5 less
player.cycle("pause")                       -- the next value; "down" as second argument: the one before

local obs = player.observe("time-pos", function(value)
    update_clock(value)
end)
obs:remove()
```

| Call | What it does |
| --- | --- |
| `player.get(name)` | The value in its own type: number, boolean, string or table. `nil` and a text when there's no such property, or it has no value now |
| `player.set(name, value)` | Sets it. For choices such as `sid` and `loop-file`, `no` can be given as `false` or `"no"`, and reads as `false` |
| `player.add(name, by)` | Adds a number. `by` can't be left out |
| `player.cycle(name, "up" \| "down"?)` | Goes to the next value and round (`"up"` when left out) |
| `player.observe(name, fn)` | Calls `fn(value)` once with the value now, then at every change. `nil`: it has no value. Returns a handle with `:remove()`. A name mpv doesn't know only gives `nil` |

> [!TIP]
> `get`, and every call that changes something, waits until mpv has a moment. That can take up to a frame of the video while it seeks. What you need at every step of `time-pos` or every move of the pointer is better observed and kept: `player.observe("duration", function(d) duration = d end)`.

### What a Plugin May Set

The same rules count for `set`, `add` and `cycle`:

| Properties | |
| --- | --- |
| Those whose type is a number, a switch, a choice, a color or a time: `pause`, `volume`, `mute`, `speed`, `aid`, `sid`, `vid`, `sub-delay`, `sub-scale`, `sub-color`, `loop-file`, `loop-playlist`, `ab-loop-a`, `brightness`, `video-zoom`, `panscan`, `video-aspect-override`, `deinterlace`, `keep-open`, `fullscreen`, ... | Free |
| `time-pos`, `percent-pos`, `playback-time`, `chapter`, `edition`, `playlist-pos`, `playlist-pos-1` | Free |
| Some texts: `title` (the window's), `sub-font`, `osd-font`, `alang`, `slang`, `vlang`, `hwdec`, `sub-codepage`, `directory-filter-types` | Free |
| `audio-device` | Free, for `"auto"` or a name in `audio-device-list` |
| `user-data/...` | Free. mpv does nothing with them |
| `stream-open-filename` | Only in an `on_load` or `on_load_fail` [hook](#hooks), by the rules of `player.open` |
| Everything else: `vf`, `af`, `glsl-shaders`, `video-crop`, `screenshot-dir`, `log-file`, `profile`, `script-opts`, `http-header-fields`, `sub-files`, `force-media-title`, `chapter-list`, ... | Asks for [`mpv`](permissions.md) |
| Switches that reach outside playback: `save-position-on-quit`, `save-watch-history`, `resume-playback`, `prefetch-playlist`, `access-references`, `load-unsafe-playlists`, `cache-on-disk`, `cookies`, `tls-verify`, `ytdl`, `terminal`, `input-default-bindings`, `idle`, `force-window`, ... | Asks for `mpv` |

Reading is free, except `clipboard` and what's under it, which asks for [`clipboard`](permissions.md), also to observe it. When that's refused, `observe` is a Lua error.

`audio-delay` includes the few milliseconds mps adds to keep the sound with the picture.

---

## Playback & Seeking

```lua
player.seek(30)                               -- 30 seconds on
player.seek(-10, "relative", "exact")         -- 10 seconds back, to the exact place
player.seek(120, "absolute")                  -- to 2:00
player.seek(50, "absolute-percent", "exact")  -- to the middle

player.frame_step()                           -- the next frame
player.frame_step(-1)                         -- the one before
player.frame_step(5, "mute")                  -- five on, without their sound

player.stop()                                 -- stops, and empties the playlist
```

| Call | Arguments |
| --- | --- |
| `player.seek(to, how?, precision?)` | `how`: `"relative"` (default), `"absolute"`, `"relative-percent"` or `"absolute-percent"`. A negative `"absolute"` counts from the end. `precision`: `"exact"`, or `"keyframes"` (quick, but lands at a keyframe near there). Left out, it's mpv's default: exact for `"absolute"`, keyframes for the rest |
| `player.frame_step(n?, how?)` | `n`: how many frames (1 when left out), negative to go back. `how`: `"play"` (default), `"mute"` (plays them without sound) or `"seek"` (jumps there, for many frames). Going back always seeks. Pauses |
| `player.stop()` | mps stays open, with nothing playing |

A seek bar that's dragged should send mpv on once it's there (`"playback-restart"`), to where the pointer is by then, not at every move.

### Subtitle Lines & Screenshots

```lua
player.sub_seek(1)                            -- to the next line; -1: the one before; 0: the start of this one
player.sub_step(1)                            -- changes sub-delay so that the next line shows now

player.screenshot()                           -- with the subtitles, into the user's folder
player.screenshot("video")                    -- "subs" (default), "video" (without them) or "window" (as large as the window)
player.screenshot("subs", `{shell.paths.data}/shot.png`)
```

- For subtitles inside the video, `sub_seek` and `sub_step` only know the lines mpv has read so far.
- Without a path the picture goes to mpv's `screenshot-dir`; if that isn't set, to the folder mps was started from.
- A path is a full one, in a folder that exists (`shell.fs.mkdir`), and its ending decides the format. A file that's there is replaced. Outside the plugin's own data and cache folders it asks for [`write_files`](permissions.md).
- `"window"` is the video at the window's size. The plugins' interface isn't in it.

---

## Opening Media & Adding Tracks

```lua
player.open("/path/to/video.mkv")                       -- in place of what plays
player.open("https://example.com/stream.mp4", "append")
player.open({ ep1, ep2, ep3 })                          -- several, in their order
player.open(path, "insert-at", 2)                       -- as the second in the playlist

player.add_track("sub", "/path/to/subs.ass")            -- and selects it
player.add_track("audio", "/path/to/dub.mka", "auto")   -- only adds it
```

`player.open(what, how?, place?)`: `what` is a path or address, or a list of them.

| `how` | |
| --- | --- |
| `"replace"` (default) | Empties the playlist and plays it |
| `"append"` | At the playlist's end |
| `"insert-next"` | Right after the entry that plays |
| `"insert-at"` | At `place`, counted from 1. Only this one (and `"insert-at-play"`) takes a place, and needs it |
| `"append-play"`, `"insert-next-play"`, `"insert-at-play"` | The same, and starts it if nothing plays |

- **Lists** go in together, which is much quicker than one call for each: the first as `how` says, the others right after it. If one of them isn't allowed, none is opened. To start at another than the first, call `player.playlist.play(i)` right after.
- **It doesn't wait**: `true` says it's in the playlist. Whether it plays is told by `"file-loaded"`, or `"end-file"` with the reason `"error"`.

`player.add_track(kind, what, how?)`: `kind` is `"sub"`, `"audio"` or `"video"`. It works once a file is loaded, and waits until the track is there.

| `how` | |
| --- | --- |
| `"select"` (default) | Adds the track and switches to it |
| `"auto"` | Adds it without switching |
| `"cached"` | Switches to it, and doesn't add the same file twice |

### What a Plugin May Open

| | |
| --- | --- |
| Files in its own folder, its data and cache folders, and the folders of plugins it depends on | Free |
| What plays now, and what the user gave mps: on the command line, dropped, or picked in a dialog to open | Free |
| Other files and folders | Asks for [`read_files`](permissions.md) |
| Addresses (`https://`, `rtsp://`, ...) | Asks for [`streams`](permissions.md), also when the plugin has `network`: mpv follows redirects and playlists by itself |
| mpv's special sources (`edl://`, `av://`, `memory://`, `-`, ...) | Asks for [`mpv`](permissions.md) |

- Give full paths, or ones that start with `~/`. A relative path starts at the folder mps was started from, not at the plugin's: `{shell.paths.plugin}/intro.mkv`.
- What a file leads to has the plugin's rights too. Each entry of a playlist or folder it opens is checked when its turn comes; one that isn't allowed is left out, with a line in the log. Without `streams`, a local file can't make mpv open an address.

---

## Playlist (`player.playlist`)

```lua
player.playlist.next()
player.playlist.prev()
player.playlist.play(3)         -- the third, also if it plays already
player.playlist.remove(2)       -- the one that plays: goes on to the next
player.playlist.move(4, 1)      -- the fourth, to before the first
player.playlist.clear()         -- all but the one that plays
player.playlist.shuffle()
player.playlist.unshuffle()     -- the order before the last shuffle

for i, entry in player.get("playlist") do
    print(i, entry.filename, entry.title, entry.current)
end
```

- Places count from 1. mpv's own `playlist-pos` counts from 0, `playlist-pos-1` from 1.
- `move(from, to)` puts an entry before the one that's at `to` now. So `move(1, 3)` makes the first the second, and one past the last place is the end.
- `next` at the last entry and `prev` at the first do nothing and return `false`.

---

## Title & Chapters

```lua
player.title = "Episode 03 — Signal Loss"   -- until the file ends
print(player.title)
player.title = nil                          -- the file's own again

player.chapters.set({
    { time = 0,    title = "Intro" },
    { time = 95.5, title = "Part 1" },
})
player.chapters.set({})                     -- none
```

- Both are free, and only for what plays now. The plugin that sets them last counts.
- `player.title` is a field, not a function. It reads as `media-title`: the plugin's title, the file's own, or the file's name. It's one line of at most 1000 bytes; the rest is cut. Setting it while nothing plays is an error. An `on_load` hook is early enough.
- Chapters can be set once the length is known (`"file-loaded"`), in any order. `title` can be left out. Those past the end are left out. The list replaces the chapters there were: to change some, give `player.get("chapter-list")` back, changed.

---

## Events & Hooks (`on`, `hook`)

### Events

```lua
local ev = player.on("file-loaded", function()
    print("Now playing:", player.title)
end)

player.on("end-file", function(info)
    if info.reason == "error" then print(info.error) end
end)

ev:remove()
```

| Event | When |
| --- | --- |
| `"start-file"` | A file is about to be opened. `info.playlist_entry_id`: the `id` of its entry in `playlist` |
| `"file-loaded"` | It's open: its tracks, length and chapters are known |
| `"seek"` | A seek starts |
| `"playback-restart"` | Playback starts, or goes on after a seek |
| `"end-file"` | It's closed. `info.reason`: `"eof"` (played to its end), `"stop"` (another was opened, or `stop`), `"quit"`, `"error"` (with a text in `info.error`) or `"redirect"` (a playlist, whose entries come next). Also `info.playlist_entry_id` |
| `"video-reconfig"`, `"audio-reconfig"` | The picture's size or format changed, or the sound's |
| `"shutdown"` | mpv itself quit. For cleaning up use `plugin.unload`, which also runs when the window is closed |

A name mpv doesn't have is an error.

### Hooks

At a hook mpv stops and waits until every handler has called `h:continue()`. That may be later, after a web request for example:

```lua
local hook = player.hook("on_load", 50, function(h)
    local url = player.get("stream-open-filename")
    if url and url:match("^custom://") then
        resolve_stream(url, function(real_url)
            if real_url then
                player.set("stream-open-filename", real_url)
            end
            h:continue()
        end)
        return
    end
    h:continue()
end)
hook:remove()
```

`player.hook(name, priority, fn)`: the priority is a whole number and can't be left out. **Higher runs first**, the other way round than in mpv's own scripts. `h.name` is the hook's name.

| Hook | When |
| --- | --- |
| `"on_before_start_file"` | Before `"start-file"` |
| `"on_load"` | Before a file is opened. `path` is the file's; `stream-open-filename` can be set to open something else instead |
| `"on_load_fail"` | It couldn't be opened. Set `stream-open-filename` to try something else, once |
| `"on_preloaded"` | It's open, and its tracks are known, but none is chosen yet: the place to set `aid` and `sid` |
| `"on_loaded"` | The tracks are chosen, and nothing plays yet |
| `"on_unload"` | Before a file is closed |
| `"on_after_end_file"` | After `"end-file"` |

- Options for only this file: `player.set("file-local-options/speed", 1.5)` in `on_load`, with the same rules as the option itself.
- `stream-open-filename` can only be set by a plugin whose own handler hasn't continued yet.
- Call `h:continue()` once: a second time is an error. If a handler fails, or its plugin is stopped, mps continues for it.

---

## Raw Commands (`command`, `command_async`)

Any of [mpv's commands](https://mpv.io/manual/stable/#list-of-input-commands). They always ask for the [`mpv` permission](permissions.md), which needs `mpv = true` under `[permissions]` in `plugin.toml`.

```lua
local res, err = player.command("expand-text", "${filename}")    -- the command's result
if err then print(err) end

player.command({ "vf", "toggle", "hflip" })                      -- as a list
player.command({ name = "seek", target = 10, flags = "absolute" })  -- arguments by name

player.command_async({ "expand-text", "${filename}" }, function(ok, res)
    print(ok, res)                                               -- false and a text when it failed
end)
```

- `command` waits until the command is done. Many commands have no result: `nil` without an `err` means it worked.
- `command_async` takes the command as a table and doesn't wait. The function can be left out. A command mpv doesn't know is a Lua error.

> [!TIP]
> Use `player.seek`, `player.open`, `player.add_track`, `player.screenshot`, `player.playlist` and `player.shaders` where they do the job: they don't need the `mpv` permission.
