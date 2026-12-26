# The Starter `core` Plugin

**mps itself only plays: it renders video and subtitles and runs plugins.** There are no buttons, menus, or key bindings unless a plugin provides them.

`plugins/core` is a **small, optional starter plugin** with the basics of a player. `packaging/install.sh` copies it to `~/.config/mps/plugins/core/` if there's no plugins folder yet. Once there is one, the script leaves it alone. Use `core` as it is, extend it from a plugin of your own, change it, or put something else in its place.

---

## What `core` Provides

- **Control bar**: previous, play, next, the time, mute, and volume at the left; audio tracks, subtitle tracks, and fullscreen at the right; above them a seek bar with a gap where each chapter begins. It shows when the pointer moves or playback pauses, and hides with the pointer.
- **Idle screen**: while nothing is loaded, "Drop files here" with buttons to open files or a folder.
- **Pause screen**: the picture dims, and a pause sign fades in over it.
- **Keys and mouse**: a click pauses, a double click toggles fullscreen, the wheel changes the volume. Keys are [below](#keys--actions).
- **Window**: the title, a size that fits the video, maximized or fullscreen as it was closed, and a screen that stays on while a video plays.
- **Desktop**: the menu bar, media controls (`shell.now_playing`), and dropped files.

It has no right-click menu and no settings window. Its settings are declared with `shell.settings.add`, so a plugin with a settings window can show them.

---

## Extending `core`

To use `core`'s slots, elements, modules, actions, and settings from your plugin, name it in your `plugin.toml`. Channel messages work without that.

```toml
[dependencies]
mps  = "[0.1,0.2)"
core = { version = "[0.1,)", required = true, order = "after" }
```

### UI Slots

| Slot | What's in it (order) |
| --- | --- |
| `core:controls.left` | `controls.previous` (`100`), `controls.play` (`110`), `controls.next` (`120`), `controls.time` (`200`), `controls.mute` (`300`), `controls.volume` (`310`) |
| `core:controls.right` | `controls.audio` (`100`), `controls.subs` (`110`), `controls.fullscreen` (`900`) |

```lua
-- The speed, left of the fullscreen button; a click brings it back to normal
local ui = shell.ui

function plugin.load()
    local label = ui.text{ text = "1×", size = 14, color = "controls", interactive = false }
    local speed = ui.box{ padding = { 6, 10 }, radius = 8, cursor = "pointer", hover = { fill = "controls/14" }, children = { label } }
    speed:on("click", function() player.set("speed", 1) return true end)
    player.observe("speed", function(v) label.text = string.format("%g×", v or 1) end)

    ui.slot("core:controls.right"):add(speed, { order = 500 })
end
```

### Named Elements

For `shell.ui.find("core:<name>", fn)` and `shell.ui.style("core:<name>", { ... })`:

| Part | Names |
| --- | --- |
| Control bar | `controls`, `controls.shade` (the dark gradient behind it), `controls.top` (holds the seek bar), `controls.row` (holds the buttons), `controls.left`, `controls.right` |
| Its buttons | `controls.previous`, `controls.play`, `controls.next`, `controls.mute`, `controls.audio`, `controls.subs`, `controls.fullscreen` |
| Its time and sliders | `controls.time`, `controls.seek`, `controls.volume`; in each slider `.line`, `.played`, and `.knob` (`controls.seek.line`) |
| On the seek bar | `controls.tip` (the time under the pointer), `controls.seek.mark` (one where each chapter begins, except at the very start) |
| List of tracks | `controls.tracks`, `controls.tracks.row`. Made each time a list opens, so they're not there at the start |
| Idle screen | `idle`, `idle.open`, `idle.open_folder` |
| Pause screen | `pause.dim`, `pause.sign` |

```lua
-- Without the pause sign, and with a bar of your own in place of core's
shell.ui.style("core:pause.sign", { visible = false })
shell.ui.style("core:controls", { visible = false })
shell.ui.style("core:controls.shade", { visible = false })
```

Its layers are `core.pause` (kept right above `subs-2`), `core` (the bar and the idle screen), and `core.lists` (the lists of tracks). Its colours by name are `text`, `controls`, `accent`, `progress`, and `panel`: change them with `shell.ui.theme:set`.

### Channel Messages

On `shell.channel("core")`:

| Message | Payload | Meaning |
| --- | --- | --- |
| `controls` | `true` or `false` | **Sent by `core`**: the control bar came or went |
| `show` | `true` or `false` | Shows the bar for a moment; `false` sends it away with the pointer until that moves |
| `hold` | `{ by =, on = }` | The bar and the pointer stay, as while a menu of yours is open |
| `rest` | `{ by =, on = }` | The pointer rests on controls of yours: the bar waits 1.3 s longer |
| `controls_cover` | `{ by =, on = }` | The bar doesn't show at all |
| `pause_cover` | `{ by =, on = }` | The pause screen (dim and sign) keeps away |
| `sign_cover` | `{ by =, on = }` | Only the pause sign keeps away |
| `stay_at_end` | `{ by =, on = }` | Each file stays at its end, paused, rather than going on to the next |

The last six count from `on = true` until `on = false` under the same name `by`. Several plugins can ask at once. Send them with `core:claims`, which also ends them when your plugin is turned off:

```lua
local claims = require("core:claims")
local hold = claims.make("myplugin.menu", { "core:hold" })
hold(true)    -- the bar stays
hold(false)   -- not for this any more

shell.channel("core"):on("controls", function(shown) print("controls:", shown) end)
shell.channel("core"):send("show", true)
```

### Exported Modules

`require("core:<module>")` gives your plugin a copy of its own:

| Module | What it has |
| --- | --- |
| `claims` | `make(by, { "core:hold", ... })` gives a function to call with `true` or `false`. `follow("core:hold", changed)` calls `changed(any)` at every claim, and gives a function that tells whether there is one. Works on channels of your own too |
| `now` | `get(property)`: the value mpv last told, without waiting for it as `player.get` does. `set(property, value)`. Good for menus and anything that runs often |
| `times` | `clock(83)` → `"1:23"`, `clock(25, 1388)` → `"00:25"` (as many digits as the second needs), `exact(119.052)` → `"1:59.052"`, `left(720)` → `"12 min left"` |
| `kinds` | `of(path)` → `"video"`, `"audio"`, or `nil`, by the file's extension |
| `steps` | Long work a little at a time: `run({ each(list, fn), other_step }, done)`. A step is called again and again until it returns `true` |
| `seek_drag` | Seeking by dragging along a bar of your own: `local drag = require("core:seek_drag")(element, "myplugin.seek")`, then `drag.to(seconds)` while dragging, `drag.drop(seconds)` at the end, and `drag.ahead(time, shown)`, which tells whether to go on showing `shown` rather than mpv's `time` |
| `menu` | Lists for menus and what they do (below) |

In `core:menu`:

| Name | What it is |
| --- | --- |
| `chapters`, `speeds`, `loops` | Functions that give items: `{ "Speed", items = menu.speeds }` |
| `tracks(kind, property)` | Such a function for tracks: `menu.tracks("audio", "aid")`, `menu.tracks("sub", "sid")` |
| `choice(property, values)` | Such a function for any property: `menu.choice("video-rotate", { { "0°", 0 }, { "90°", 90 } })` |
| `audio(tracks)`, `subs(first, second)` | The submenus of Media, made from lists of tracks |
| `open_files()`, `open_folder()`, `add_subs()` | The dialogs that open files or a folder, or add a subtitle file |
| `speed(way)` | The next faster (`1`) or slower (`-1`) speed, or normal (`0`). Gives the new speed |
| `shuffle(on)`, `shuffled()` | Shuffles the playlist or puts it back, and whether it's shuffled |
| `SPEEDS`, `SPEED_CHOICES`, `ASPECTS`, `matches(choice, value)` | The lists behind the menus, and whether a choice is a property's value |

### Keys & Actions

Menu items can run these by name (`action = "core:mute"`), and `shell.keys.of("core:mute")` gives an action's keys. The user can change all of them.

| Group | Actions (keys) |
| --- | --- |
| Playback | `pause` (Space, k, p, MediaPlayPause), `pause.on` (MediaPause), `forward` (Right, l), `back` (Left, j), `forward.little` (Shift+Right), `back.little` (Shift+Left), `forward.far` (Ctrl+Right), `back.far` (Ctrl+Left), `chapter.next` (PageUp), `chapter.previous` (PageDown), `frame.next` (.), `frame.previous` (,), `speed.up` (]), `speed.down` ([), `speed.normal` (Backspace), `next` (Enter, MediaNext), `previous` (MediaPrev) |
| Sound | `volume.up` (Up, 0, VolumeUp), `volume.down` (Down, 9, VolumeDown), `mute` (m, VolumeMute), `audio.next` (#) |
| Subtitles | `subs` (V), `subs.next` (S), `subs.larger`, `subs.smaller` (no keys), `subs.earlier` (z), `subs.later` (Z) |
| Window | `fullscreen` (f), `fullscreen.leave` (Escape), `on_top` (T), `screenshot` (Ctrl+s), `open` (Ctrl+o), `quit` (q) |

A binding of your own on the same key with a higher `priority` that returns `true` goes before `core`'s.

### Menu Bar Parts

For `shell.menu.replace("core:<name>", items)`, and to place parts of your own between them:

| Menu | Parts (order) |
| --- | --- |
| File | `file` (`100`), `plugins` (`185`), `quit` (`190`) |
| Playback | `playback` (`200`), `playback.more` (`220`) |
| Media | `audio` (`300`), `subs` (`310`), `video` (`320`) |

### Settings

Read them with `shell.settings.get("core:seek_step")`. Without a settings window, change them in `~/.local/share/mps/core/settings.json` while mps isn't running, as in `{ "seek_step": 30 }`.

| Page | Setting | Default | Effect |
| --- | --- | --- | --- |
| Playback | `start_speed` | mpv's `speed` | The speed mps starts with |
| | `seek_step` | `10` | Seconds for `forward` and `back`: `5`, `10`, or `30` |
| | `keep_awake` | `true` | The screen stays on while a video plays |
| | `quit_when_done` | `false` | Quits at the end of the playlist; otherwise the last file stays at its end, paused |
| Interface/Controls | `controls` | `true` | The control bar |
| | `hide_after` | `2.2` | Seconds until the bar and the pointer hide (`0.5` to `10`) |
| | `pause_dim` | `60` | How dark the picture gets while paused, in % (`0` to `90`) |
| | `pause_sign` | `true` | The pause sign |
| Interface/Mouse | `click` | `"pause"` | Or `"none"` |
| | `double_click` | `"fullscreen"` | Or `"none"` |
| | `wheel` | `"volume"` | Or `"seek"`, `"none"` |
| Interface/Window | `restore_state` | `true` | Opens maximized or fullscreen if it was closed that way |
| | `fit_video` | `true` | The window takes the video's size, until the user resizes it |
| | `fit_max` | `90` | The most of the screen it takes then, in % (`30` to `100`) |
| | `menu_bar` | `true` | The menu bar in the window, if the desktop shows none |
| Picture | `screenshot_subs` | `true` | Screenshots with subtitles |

`core` sets mpv's `keep-open`, `directory-mode`, and `directory-filter-types` itself, so those in `config.toml` don't count while it runs. Rather than setting `keep-open`, use `stay_at_end`.

---

## Replacing `core`

`core` is a plugin like any other: mps doesn't need it and treats it no differently.

- **Turn it off**: put a dot before its folder's name (`~/.config/mps/plugins/.core`), or call `shell.plugins.disable("core")` from a plugin that doesn't require it. What requires `core` stops with it.
- **Remove it**: delete the folder. As long as there's a plugins folder, installing mps again doesn't bring it back.
- **Start from it**: change the files in `~/.config/mps/plugins/core/`; updates of mps leave them alone. To keep `core` beside your copy, give the copy another folder and another `name` in `plugin.toml`.
