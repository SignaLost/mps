# Desktop, Menus & Dialogs

Reference for `shell.menu`, `shell.context_menu`, `shell.now_playing`, `shell.dialog`, and `shell.open`.

---

## Menu Bar (`shell.menu`) & Context Menu (`shell.context_menu`)

Two separate menus: what's added to one isn't in the other.

- **`shell.menu`** is the window's menu bar. All plugins add to the same one, and the desktop's style decides how it looks.
- **`shell.context_menu`** is a list of items for a right click. mps only keeps the list; a plugin has to draw it (`core` doesn't).

```lua
local function speed(v) return function() player.set("speed", v) end end
local function at_speed(v) return function() return player.get("speed") == v end end

local h = shell.menu.add("Playback", {
    { "Play/Pause", key = "Space", action = function() player.cycle("pause") end },
    { "Mute", checked = function() return player.get("mute") end, action = "mute" },   -- made with shell.keys.add
    "-",
    { "Playback Speed", heading = true },
    { "Speed", items = {
        { "Normal", radio = at_speed(1), action = speed(1) },
        { "2×",     radio = at_speed(2), action = speed(2) },
    } },
}, { order = 215, name = "speed" })
h:remove()

-- For a right click
shell.context_menu.add({
    { "Faster", icon = "speed", hint = function() return player.get("speed") .. "×" end, action = speed(2) },
}, { order = 150, name = "speed" })

for _, item in shell.context_menu.items() do
    if item ~= "-" then print(item[1], item.hint) end
end
```

### Functions

| API | Purpose |
| --- | --- |
| `shell.menu.add(title, items, { order =, name =, line = }?)` | Adds a part to the menu with that title, which is made if there's none. Lower `order` comes first (`0` if left out); a menu stands where its first part does. `line = false`: no line between it and the part before |
| `shell.menu.replace("other:name", items)` | Puts other items where a named part is, of your own or of a plugin in `[dependencies]`. `{}` leaves the part out |
| `shell.menu.update()` | Has the bar read again, when something changed that mps can't know of |
| `shell.menu.in_window(on)` | Whether the bar may be in the window where the desktop doesn't show it (yes, unless told otherwise) |
| `shell.context_menu.add(items, { order =, name =, line = }?)`, `.replace(name, items)` | The same for the right-click menu |
| `shell.context_menu.items()` | For the plugin that draws it: the items now, as below, with functions already asked. In them `items` is a function that gives the submenu, and `action` a function to call |

`add` and `replace` return a handle whose `:remove()` takes it back.

### Items

An item is `"-"` (a line) or a table that begins with its label:

| Field | Meaning |
| --- | --- |
| `[1]` | The label |
| `action` | A function, or the name of a `shell.keys.add` action (`"mute"`, or `"other:mute"` of a plugin in `[dependencies]`), whose key is then shown |
| `items` | Instead of `action`: the submenu |
| `checked` | On or off, with a tick |
| `radio` | Instead of `checked`: one of several, and whether it's the one |
| `key` | The key to show beside it. Only shown: `shell.keys` makes it work |
| `enabled` | `false` greys it. An item with neither `action` nor `items` is always grey |
| `always` | `true`: it works while a `modal` popup is open, when all others are grey |
| `heading` | `true`: a title over the items after it. It can have nothing else |
| `icon`, `hint`, `dot` | An icon's name, a few letters at the right, a colour. Only for the right-click menu; the menu bar leaves them out |

- **Functions**: the label and every field but `action`, `always`, and `heading` can be a function that gives the value, and so can a whole list of items. They're asked when the menu is read.
- **Keeping the bar up to date**: mps notes which properties those functions read with `player.get`, and reads the bar again when one changes. For anything else, such as your own variables, call `shell.menu.update()`. Keep the functions quick, and don't read `time-pos` in them.
- **Empty parts**: a menu with nothing in it isn't shown. Lines at the ends or next to each other are left out, and so is a heading with nothing under it.
- **Mistakes** in what you give to `add` are errors. Those in what a function gives are in the log, and the rest of the menu is shown.
- **Where the bar shows**: by the desktop, if it has a global menu (the D-Bus name `com.canonical.AppMenu.Registrar`, as in KDE Plasma). Otherwise Qt 6 or GTK 4 draws it at the top of the window, except in fullscreen. Never both.

---

## Desktop Media Controls (`shell.now_playing`)

What plays, as the desktop shows it (MPRIS2, `org.mpris.MediaPlayer2`): in a panel, on the lock screen, for media keys, in KDE Connect.

```lua
local now = shell.now_playing

now.state        = "playing"              -- "playing", "paused", or nil: the desktop shows no player
now.title        = "Track Title"
now.artist       = "Artist Name"
now.album        = "Album Title"
now.picture      = "/path/to/cover.jpg"   -- a file the plugin may read; an address is an error
now.position     = 42.5                   -- seconds
now.length       = 240                    -- seconds
now.speed        = 1
now.volume       = 80                     -- 100 is full
now.can_next     = true                   -- these three: false unless set
now.can_previous = false
now.can_seek     = true

-- What's pressed there
now:on("play",     function() player.set("pause", false) end)
now:on("pause",    function() player.set("pause", true) end)
now:on("stop",     function() player.stop() end)
now:on("next",     function() play_next() return true end, { priority = 10 })   -- true: lower priorities don't run
now:on("previous", function() player.playlist.prev() end)
now:on("seek",     function(seconds) player.seek(seconds, "absolute", "exact") end)
now:on("volume",   function(v) player.set("volume", v) end)
now:on("speed",    function(v) player.set("speed", v) end)
```

- **`core` does all of this** for any file. Set only what you know better.
- **Whose value counts**: each plugin sets its own. If several set a field, the plugin that loaded last counts. `nil`, or the plugin stopping, gives it back to the others. Reading gives the value that's shown.
- **`position`** goes on by itself while playing, at `speed`. Set it only after a seek, a pause, or a wait.
- **No permission needed**, except for `picture`, which the desktop reads: it goes by `read_files`. If that's refused, the log says so and no picture is set.
- Other programs can't open files or quit mps through it.

---

## Native File Dialogs (`shell.dialog`)

The desktop's own dialogs, through `xdg-desktop-portal`. Playback goes on meanwhile.

```lua
local dialog = shell.dialog.open({
    title = "Open Subtitles",
    at    = "~/Videos",
    types = { { "Subtitles", "srt", "ass" }, { "All Files", "*" } },
}, function(path, err)
    if path then player.add_track("sub", path) end
end)
dialog:close()   -- takes it away again

shell.dialog.save({ name = "playlist.m3u" }, function(path, err)
    if path then shell.fs.write(path, "#EXTM3U\n") end
end)
```

| Option | Meaning |
| --- | --- |
| `title` | The dialog's title (`"Open"`, `"Open folder"`, or `"Save"` if left out) |
| `at` | The folder to start in, or a file in it |
| `types` | What can be chosen: extensions (`{ "srt", "ass" }`), or groups that begin with a name |
| `folder` | `open` only. `true`: a folder instead of a file |
| `many` | `open` only. `true`: several; the function gets a list, also of one |
| `name` | `save` only: the file name to suggest |

- **The function** gets the path; `nil` if the user cancelled or it was closed; `nil` and why if it couldn't be shown. The options can be left out: `shell.dialog.open(fn)`.
- **One at a time**: asking for a second while one is open gives it `nil` and an error.
- **Permissions**: what's picked in `open` is free to read for your plugin until mps closes, a folder with what's in it except hidden folders. What's picked in `save` is free to write too, except where plugins may never write (hidden files in the home folder, system folders, mps's own files).

---

## Opening URLs & External Apps (`shell.open`)

```lua
shell.open("https://example.org/page")      -- in the user's browser
shell.open(path)                            -- a file or folder, in the app that's set for it
shell.open(path, { ask = true })            -- the user chooses the app
shell.open(path, { reveal = true })         -- in the file manager, with the file selected

local ok, err = shell.open("mailto:hi@example.org")   -- false and why, if it's refused or there's no such file

shell.open("https://example.org", function(ok, err)   -- how it went
    if not ok and err then shell.log.warn(err) end    -- (false without err: the user cancelled choosing an app)
end)
```

- **Permission**: `open_apps`, declared in `plugin.toml`. The user is asked for each website, folder, or kind of link (`mailto:`).
- **Programs and scripts** need `programs` instead, as opening one may run it: `.desktop`, `.sh`, `.appimage`, `.exe`, `.jar`, `.flatpakref`, and the like, and any file that begins as an ELF or Windows program or with `#!`. With `reveal` it's `open_apps` again.
- **Links**: one with a name or password in it (`https://user@host/`) or with spaces is refused. `reveal` is for files only, and `ask` and `reveal` don't go together.
- Without the function, `true` means it's on its way. What goes wrong after that is in the log.
