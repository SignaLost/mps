# Files, Data, Media, HTTP & Settings

Reference for files (`shell.fs`), text formats (`shell.json`, `shell.toml`, `shell.gzip`), databases (`shell.db`), other programs (`shell.run`), the clipboard (`shell.clipboard`), media files (`shell.media`), web requests (`shell.http`), and settings (`shell.settings`).

Back to [API Reference](../API.md).

---

## Files & Folders (`shell.fs`)

A plugin has three folders of its own:

| Path | Read | Write |
| --- | --- | --- |
| `shell.paths.data` (`~/.local/share/mps/<plugin>`) | Free | Free |
| `shell.paths.cache` (`~/.cache/mps/<plugin>`) | Free | Free |
| `shell.paths.plugin` (where it's installed) | Free | Never |

Also free to read are the install folders of the plugins in its `[dependencies]`, and what the user picked in a dialog or dropped on the window. Anything else asks for [`read_files` or `write_files`](permissions.md), and some places are closed to every plugin ([which ones](permissions.md#built-in-limits)).

```lua
local text, err = shell.fs.read(shell.paths.plugin .. "/plugin.toml")
local ok, err = shell.fs.write(shell.paths.data .. "/state.json", shell.json.encode(state))
shell.fs.write(shell.paths.data .. "/events.log", line .. "\n", { append = true })
```

Paths are full ones, or start with `~/`. A relative path is in the plugin's own install folder, so it can only be read.

`settings.json` in the data folder belongs to [`shell.settings`](#plugin-settings-shellsettings). Leave it alone.

### Synchronous vs. Asynchronous Calls

Every `shell.fs` function returns its result at once, or takes a function as its last argument and gives the result to that:

```lua
shell.fs.list(dir, { deep = true }, function(entries, err)
    if not entries then
        shell.log.warn(err)
        return
    end
    for _, entry in entries do
        print(entry.name, entry.type, entry.size)
    end
end)
```

- Without a function, the plugin waits, and so do all the others. Use one for anything that may take long: big files, `deep` lists, network drives.
- With a function, the work is done on a thread of the plugin's own, in the order it was asked for. When mps closes, it waits up to 5 s for what's left.
- What goes wrong on the disk, or isn't allowed, is a result: `nil` and why, or `false` and why for calls that change something. A mistake in the call (a missing path, an unknown option) is an error.

### API Summary

| Function | Returns | Notes |
| --- | --- | --- |
| `shell.fs.read(path, fn?)` | The content, or `nil, err` | Up to 256 MiB |
| `shell.fs.write(path, data, { append = true }?, fn?)` | `true`, or `false, err` | `data` is a string. Makes missing folders. The old file is replaced only once the new one is whole; `append` adds to it in place |
| `shell.fs.list(folder, { deep = true }?, fn?)` | A list of entries, or `nil, err` | Sorted by name, with `Episode 2` before `Episode 10`. `deep` lists what's in a folder right after it, and doesn't go into links or folders the plugin may not read |
| `shell.fs.info(path, fn?)` | One entry, or `nil, err` | |
| `shell.fs.copy(from, to, fn?)` | `true`, or `false, err` | Files only. Replaces a file that's in the way |
| `shell.fs.rename(from, to, fn?)` | `true`, or `false, err` | Files and folders, but folders not to another disk. Replaces a file that's in the way |
| `shell.fs.mkdir(path, fn?)` | `true`, or `false, err` | With the folders above it. Fine if it's there already |
| `shell.fs.remove(path, { deep = true }?, fn?)` | `true`, or `false, err` | A file or an empty folder; `deep` for a folder with everything in it. It's gone, not in the trash |

An entry has these fields:

- `name`: The file's or folder's name.
- `path`: Its path.
- `type`: `"file"`, `"folder"`, or `"other"`.
- `size`: Size in bytes.
- `time`: When it was last changed, in seconds, as `os.time()` counts.
- `link`: Whether it's a symbolic link. The other fields are about what it leads to.
- `real`: Where it really is, with links followed. Only `info` has this.

### Watching for Changes (`shell.fs.watch`)

```lua
local watch = shell.fs.watch("~/Videos", { deep = true }, function(paths, err)
    if not paths then return shell.log.warn(err) end       -- it can't be watched
    for _, path in paths do print("changed:", path) end
end)
watch:cancel()
```

- `path` is a folder, or one file. `{ deep = true }` watches the folders in it too, also those made later. It doesn't go into links or folders the plugin may not read.
- The function gets the paths of what was made, changed, moved, or deleted. What comes close together is told at once: 0.3 s after the last change, or every 2 s while they go on.
- A file that's being written is told once it's finished. Something moved is told by its old and its new path.
- If more happens at once than the system keeps track of, the list has the watched folder itself: look at all of it again.
- Changes made by another computer on a network drive aren't noticed.
- It asks for `read_files`, as `list` does.

---

## JSON, TOML & Gzip (`shell.json`, `shell.toml`, `shell.gzip`)

```lua
-- JSON
local data, err = shell.json.decode(raw)
local compact   = shell.json.encode(data)
local pretty    = shell.json.encode(data, { pretty = true })

-- TOML
local manifest, err = shell.toml.decode(toml_str)
local serialized    = shell.toml.encode({ section = { enabled = true } })

-- Gzip
local packed        = shell.gzip.encode("payload")
local unpacked, err = shell.gzip.decode(packed)
shell.gzip.decode(large_blob, function(out, err)
    -- done in the background, like shell.fs
end)
```

- Decoding bad data gives `nil, err`.
- A table to encode is a list without gaps, or has only strings as keys. A mix, a function, text that isn't UTF-8, or a table that contains itself is an error.
- An empty table is written as `{}`, unless it came from an empty JSON or TOML list.
- `null` in JSON is `nil`: the entry isn't there. Dates in TOML become strings.
- `gzip.decode` gives at most 256 MiB.

---

## SQLite Databases (`shell.db`)

For what's too much for a settings file, or is searched and changed piece by piece. A database is a file in the plugin's own `data` or `cache` folder, so it needs no permission.

```lua
local db, err  = shell.db.open("library")                    -- <shell.paths.data>/library.db
local cache_db = shell.db.open("thumbs", { cache = true })   -- <shell.paths.cache>/thumbs.db
local mem_db   = shell.db.open()                             -- in memory
```

- **Names** have at most 99 characters: ASCII letters, digits, `_`, or `-`.
- **Errors**: `open` gives `nil, err` if the file can't be opened. A mistake in the SQL is an error.
- **Limits**: SQL reaches no other file. `ATTACH`, `VACUUM INTO`, and extensions are refused, and so are all pragmas but `user_version`, `data_version`, `foreign_keys`, `foreign_key_check`, `table_info`, `table_xinfo`, `index_list`, `index_info`, and `optimize`. Everything waits while a statement runs, so one that takes 4 s is stopped, with an error. In the background it may take 60 s.

### Queries & Transactions

```lua
db:run([[
    CREATE TABLE IF NOT EXISTS history (
        path TEXT PRIMARY KEY,
        pos  REAL NOT NULL,
        seen INTEGER NOT NULL
    )
]])

-- values for ? in order, or for :name from one table
db:run("INSERT OR REPLACE INTO history (path, pos, seen) VALUES (?, ?, ?)", path, pos, os.time())
db:run("UPDATE history SET pos = :pos WHERE path = :path", { path = path, pos = pos })

local rows  = db:rows("SELECT path, pos FROM history ORDER BY seen DESC LIMIT ?", 20)
local first = db:row("SELECT * FROM history WHERE path = ?", path)
local count = db:value("SELECT COUNT(*) FROM history")

db:transaction(function()
    for _, item in items do
        db:run("INSERT INTO history VALUES (?, ?, ?)", item.path, item.pos, item.seen)
    end
end)
```

| Method | Returns |
| --- | --- |
| `db:run(sql, ...)` | How many rows changed, and the last new row's id. Without values it can be several statements, separated by `;` |
| `db:rows(sql, ...)` | A list of tables, with the columns' names as keys |
| `db:row(sql, ...)` | The first row, or `nil` |
| `db:value(sql, ...)` | The first column of the first row, or `nil` |
| `db:transaction(fn)` | What `fn` returns. If `fn` fails, nothing it did is kept, and the error goes on. One inside another undoes only its own part |

With a function as the last value, `run`, `rows`, `row`, and `value` work in the background, and the function gets what they return, or `nil, err`:

```lua
db:rows("SELECT * FROM history WHERE path LIKE ?", "%night%", function(rows, err)
    if rows then show(rows) end
end)
```

Use it for searches through a lot. These statements are done one after another, over a connection of their own, so they see only what's been committed. They can't be used inside `db:transaction` or with a database in memory. When mps closes, a `run` that was asked for is still finished (it waits up to 5 s).

- `nil` is `NULL`; `true` and `false` are stored as `1` and `0`. A table can't be stored: encode it first.
- Many changes in one transaction are much faster than one by one.
- `PRAGMA user_version` is a number of the plugin's own, for telling which tables a file has.

---

## Other Programs (`shell.run`)

```lua
shell.run({ "ffprobe", "-v", "error", "-show_format", "-of", "json", file }, function(result, err)
    if not result then return shell.log.warn(err) end      -- refused, not installed, or it took too long
    if result.status == 0 then print(result.stdout) else print(result.stderr) end
end)

local job = shell.run({ "sort" }, { input = text, timeout = 10 }, function(result) end)
job:cancel()                                               -- stops it; the function isn't called
```

`shell.run(command, options?, fn?)` starts a program in the background. `command` is a list: the program, by its name or full path, and what it's given. There's no shell in between, so nothing in the arguments needs quoting, and `*`, `~`, and `|` mean nothing special.

| Option | Details |
| --- | --- |
| `input` | A string the program reads from its standard input. Left out, there's nothing to read |
| `folder` | The folder it runs in. Left out: the plugin's data folder |
| `timeout` | Seconds after which it's stopped. Left out, it may run as long as it likes |

- `result.status` is `0` when all went well, by custom. A program ended by a signal has 128 and the signal's number.
- `result.stdout` and `result.stderr` are what it wrote, up to 64 MiB each. Writing more stops it, with an error.
- A program is stopped with its plugin, and when mps closes.
- It asks for [`programs`](permissions.md), for each program by itself. For what's in a media file, and pictures from it, `shell.media` needs no program.

---

## The Clipboard (`shell.clipboard`)

```lua
local ok, err = shell.clipboard.set("https://example.org/watch")
shell.clipboard.get(function(text, err)
    if text then print(text) end               -- nil: there's no text on it
end)
```

Both ask for [`clipboard`](permissions.md). Copying and pasting in a `shell.ui.input` is the user's own doing and needs no permission. The desktop gives a window the clipboard only while it has the focus, so use these after a click or a key. `get` gives at most 1 MiB.

---

## Media Inspection & Thumbnails (`shell.media`)

What's in a media file, and pictures from it, read with FFmpeg's libraries beside mpv. Playback isn't touched, and no other program is run.

```lua
shell.media.info(video_path, function(info, err)
    if not info then return end
    print(info.duration, info.title, info.tags.artist)
    for _, track in info.tracks do
        print(track.type, track.id, track.codec, track.lang)
    end
end)
```

> [!NOTE]
> `shell.media` reads **files on this computer** only, not addresses. The file that's playing is free: give `player.get("path")` as it is. Others follow the rules of `shell.fs`. A file that leads to others (a playlist, FFmpeg's concat) gives an error.

### Functions

| Function | Gives |
| --- | --- |
| `shell.media.info(path, fn?)` | What's in the file (below) |
| `shell.media.frame(path, at, opts?)` | A handle for the picture at `at`: seconds, or a percentage such as `"45%"` |
| `shell.media.cover(path, opts?)` | A handle for the cover in the file |
| `shell.media.keyframes(path, from?, to?, fn?)` | A list of the keyframes' times in seconds |
| `shell.media.frame_times(path, from?, to?, fn?)` | A list of the times at which each frame is shown |
| `shell.media.frame_rate(path, at?, fn?)` | Frames per second around `at`, measured. `at` is `0` if left out |
| `handle:save(out_path, fn?)` | Writes the picture as `.jpg`, `.png`, or `.webp`, by the rules of `shell.fs.write` |

Those with `fn?` work like `shell.fs`: without the function they return the result, or `nil, err` (`save`: `true`, or `false, err`).

`frame` and `cover` only say which picture. It's read when something shows it, or when it's saved. A handle goes wherever a picture does, such as an image's `source`:

```lua
image.source = shell.media.frame(video_path, 90, { max = 640 })
shell.media.cover(video_path):save(shell.paths.cache .. "/cover.jpg", function(ok, err) end)
```

### `info` Fields

- `duration`: Seconds, or `nil` if it isn't known.
- `format`: FFmpeg's name for the container, such as `"matroska,webm"`.
- `title`, `tags`: The title, and all tags with their names in lower case.
- `cover`: Whether there's a cover in it.
- `chapters`: A list of `{ time, title }`.
- `tracks`: A list. Each track has `type` (`"video"`, `"audio"`, or `"sub"`), `id` (as in mpv's `track-list`), `codec`, `title`, `lang`, `default`, `forced`, `cover` (a picture, not a video), and where they apply `width`, `height`, `fps`, `channels`, and `samplerate`.

### `frame` & `cover` Options

- `max`: Longest side in pixels. A frame has `320` if it's left out, a cover its own size. `8192` is the most. A picture is never enlarged.
- `keep`: `true` keeps the picture on disk for the next time, in `~/.cache/mps/pictures.db`, one file for all plugins. When it's larger than 256 MiB at the start of mps, those not shown for the longest go. Good for lists that come back, not for a seek bar.

Only for frames:

- `exact`: `true` for the very frame at `at`. Without it, it's the keyframe before, which is much faster but can be seconds away.
- `crop`: `{ x, y, width, height }` in the video's own pixels.
- `aspect`: Width through height, such as `16 / 9`, after the crop. Left out, it's as the file says.
- `rotate`: `0`, `90`, `180`, or `270` degrees clockwise, in place of what the file says.

---

## HTTP Requests (`shell.http`)

Web requests in the background (built on ureq and rustls). They need `network` in the plugin's `[permissions]`, and the user's Yes for each site.

```lua
local req = shell.http.request({
    url      = "https://api.example.com/shows?q=night",
    headers  = { Accept = "application/json" },
    timeout  = 15,
    progress = function(e)
        -- e.done: bytes so far; e.total: of how many, or nil if the server doesn't say
    end,
}, function(res, err)
    if not res then
        shell.log.warn("request failed:", err)
        return
    end
    if res.status == 200 then
        local data = shell.json.decode(res.body)
    end
end)

-- stops it; neither function is called after this
req:cancel()
```

The function gets `res`, or `nil, err` when the request was refused or failed. A status such as 404 is an answer, not an error.

- `res.status`: The status, a number.
- `res.headers`: The headers, with their names in lower case. One sent several times is joined with `", "` (`set-cookie`: one per line).
- `res.body`: The content, a string.
- `res.path`, `res.size`: In place of `body`, when it went into a file (`to`).

### Shorthand & Options

`shell.http.request(url, fn)` is a plain `GET`.

| Option | Type | Details |
| --- | --- | --- |
| `url` | `string` | `http://` or `https://` |
| `method` | `string?` | `"GET"` (default), `"POST"`, `"PUT"`, `"PATCH"`, `"DELETE"`, `"HEAD"` |
| `headers` | `table?` | Names and values, all strings. `Host` can't be set |
| `body` | `string?` | What to send |
| `timeout` | `number?` | Seconds for the whole request, `30` if left out. With `to` and no `timeout` it may take as long as it needs, but not 30 s without anything coming. Time spent on a permission prompt doesn't count |
| `to` | `string?` | A file for the content, by the rules of `shell.fs.write` |
| `progress` | `function?` | Called at most ten times a second with `{ done, total }`, and once at the end |

### Downloads (`to`)

```lua
shell.http.request({
    url = "https://api.example.com/titles.gz",
    to  = shell.paths.cache .. "/titles.gz",
}, function(res, err)
    if res and res.path then print(res.path, res.size) end
end)
```

- The old file stays until the new one is whole. An error or `:cancel()` leaves it as it was.
- If the server answers with anything but success (404, or 304), no file is written, and the answer is in `res.body` as usual.
- Packed files stay packed; `shell.gzip.decode` unpacks them.
- Downloads end when mps closes.

### Redirects & Limits

- Connections are kept for 15 s and used again for the next request to the same server.
- A plugin has at most 6 requests at a time with one server (downloads with `to` don't count); more wait their turn, which doesn't count towards their `timeout`.
- Without `to`, an answer can have 64 MiB. A larger one is an error.
- Up to 10 redirects are followed. Each site on the way needs its own permission, and is asked about before mps connects to it.
- When a redirect leads to another server, only the headers `Accept`, `Accept-Language`, `User-Agent`, `Range`, and `Content-Type` go along, so keys stay with the server they were for.

---

## Plugin Settings (`shell.settings`)

A plugin says what can be set. mps keeps the values, checks them, and tells whoever asked. Any plugin can draw a window for them, from `shell.settings.pages()`; core has none.

```lua
local S = shell.settings

S.add("Playback", {
    { "Resume", "resume", true },
    { "Seek Step", "seek_step", 5, range = { 1, 60 }, step = 1, unit = "s" },
    { "Quality", "quality", "auto", choices = { { "Auto", "auto" }, { "1080p", 1080 }, { "720p", 720 } } },
    { "Ask First", "resume_ask", false, about = "Before going to the old position",
      shown = function() return S.get("resume") end },
    { "API Key", "api_key", "", kind = "secret", hint = "Paste your key" },
    { "Positions", button = "Clear…", action = function() clear_positions() end },
}, {
    title = "Resuming",
    order = 10,
    icon  = "play_circle",
})
```

**`S.add(page, items, options?)`** adds a group of settings to a page. `page` is a title, or `"Page/Part"` for a part of a page. Any plugin can add to any page, and a page that isn't there is made. `"Keys"` is only for [`shell.keys.add`](window-and-input.md). It returns a handle with `:remove()`.

The options, all optional: `title` and `about` for the group, `order` (a number, `0` if left out; lower ones come first), and `icon` for the page.

### Supported Item Kinds & Fields

An item starts with its label, its name, and its default. What it is follows from the default and one field:

| Kind | How it's written |
| --- | --- |
| Switch | The default is `true` or `false` |
| Choice | `choices = { { "Label", value }, ... }`, or a function that returns such a list. A value is text, a number, `true`, or `false` |
| Number | `range = { least, most }`, required for numbers. Optional: `step`, `unit` (text after the number), `zero` (text shown for `0`) |
| Text | The default is text. Optional: `hint`, shown while it's empty |
| Color | `kind = "color"`: `"#rrggbb"`, or the name of a theme color |
| Folder, file | `kind = "folder"` or `kind = "file"`: a full path or one from `~/`, or `""` for none |
| Secret | `kind = "secret"`: text for keys and passwords, shown as dots. Optional: `hint` |
| Button | No name and no default: `{ "Label", button = "Text", action = fn }` |

Every item can also have:

- `about`: A line under the label.
- `words`: Other words a search finds it by.
- `enabled`: `false`, or a function that returns it, greys the item.
- `shown`: `false`, or a function that returns it, hides the item.

Names have letters, digits, `_`, `-`, and `.`, and each can be used once per plugin. A default that doesn't fit its own item is an error.

### Reading, Writing & Observing

```lua
local step = S.get("seek_step")
S.set("seek_step", 10)
S.set("seek_step", nil)                 -- back to the default

local watch = S.observe("seek_step", function(value)
    -- called at once with the current value, and on every change
end)
watch:remove()

local any = S.on("change", function(name, value)
    -- every plugin's settings; the name has its plugin: "other:seek_step"
end)
```

| Call | Does |
| --- | --- |
| `S.get(name, default?)` | The value. `default` is for names that were never added |
| `S.set(name, value)` | Changes it. A value that doesn't fit the item is an error |
| `S.observe(name, fn)` | Calls `fn(value)` at once and on every change. Returns a handle with `:remove()` |
| `S.on("change", fn)` | Calls `fn(name, value)` on every change of any plugin's settings. Returns a handle with `:remove()` |
| `S.all()` | What this plugin has saved, by name: only what differs from the defaults |
| `S.pages()` | Everything there is to set, from all plugins, for a settings window |

A setting of another plugin is named `"other:seek_step"`. That needs `other` in `[dependencies]`, and a setting `other` has added.

**`S.pages()`** gives a list of pages. A page has `title`, `path`, `icon`, `sections`, and `pages` (its parts, made the same way). A section has `title`, `about`, `plugin`, and `items`. An item has:

- `label`, `about`, `words`, `plugin`, and `kind`: `"switch"`, `"number"`, `"choice"`, `"text"` (with `secret`), `"color"`, `"folder"`, `"file"`, `"button"`, or `"keys"`.
- What was declared: `default`, `least`, `most`, `step`, `unit`, `zero`, `hint`, `button`.
- `name`, with its plugin, and the functions `get()`, `set(value)`, and `is_set()` (whether it differs from the default). A button has `press()` instead.
- The functions `enabled()` and `shown()`, and `choices()` for a choice.

Values are kept in `settings.json` in the plugin's data folder, written shortly after a change. Names that were never added can be set and read too; they aren't checked or shown.

> [!IMPORTANT]
> - Reading another plugin's settings is free. Changing one, or pressing its button, asks for the [`settings` permission](permissions.md).
> - A **secret** can be read only by its own plugin. Every other plugin gets `""`. In `settings.json` it's plain text.
