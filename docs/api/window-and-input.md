# Window, Input & Channels

Reference for `shell.window`, `shell.cursor`, `shell.pointer`, `shell.keys`, and `shell.channel`.

Every `:on(...)`, `shell.keys.bind`, `shell.keys.on`, and `shell.keys.add` below returns a handle whose `:remove()` takes the handler back. An event name that doesn't exist is an error.

---

## `shell.window`

In `plugin.load()`, before the window exists, these set how it opens. Afterwards they are requests, which the compositor may refuse.

```lua
-- In plugin.load(): how the window opens
shell.window:resize(1280, 720)               -- 960x540 if nobody says
shell.window:min_size(480, 270)              -- 160x90 if nobody says; min_size() goes back to that
shell.window.title = "mps"
shell.window.floating_size = { 1088, 612 }   -- taken whenever the window floats, also back from maximized; nil: none

-- At any time
shell.window.fullscreen  = true
shell.window.maximized   = false
shell.window.on_top      = true    -- above other windows; KWin only, stays false elsewhere
shell.window.keep_awake  = true    -- the screen doesn't blank or lock; true or false only
shell.window.transparent = true    -- the desktop shows where nothing is drawn, as in the black bars; true or false only
shell.window:minimize()            -- Wayland gives an app no way back from this

-- Events
shell.window:on("change", function(changed)
    if changed.fullscreen then print("fullscreen is now", shell.window.fullscreen) end
end)
shell.window:on("resize", function(w, h) print(w, h) end)   -- logical pixels
shell.window:on("drop", function(e)
    if not e.over_ui then player.open(e.paths) end
end)
shell.window:on("close", function() print("closing") end)   -- the close button; mps quits after it
```

### Events

| Event | Gets |
| --- | --- |
| `change` | A table with `true` for each thing that changed: `width`, `height`, `scale`, `maximized`, `fullscreen`, `focused`, `resizing`, `tiled`, `suspended`, `normal_width`, `normal_height`, `bounds`, `screen`, `screen_refresh`, `on_top`, `shown`. Read the new values from `shell.window` |
| `resize` | The new width and height, in logical pixels. For layout use `shell.ui:on("resize")`, which is in interface units. While the window is being resized, sizes in between can be left out; the last one always comes |
| `drop_enter`, `drop_leave` | Something is dragged over the window, or no longer. `drop_enter` has `e.type` (`"files"` or `"text"`), `e.x`, `e.y`, `e.over_ui`; `drop_leave` has nothing, and comes before `drop` too |
| `drop` | `e.paths` and `e.urls` (lists, empty if there are none), `e.text` (or `nil`), `e.type`, `e.x`, `e.y`, `e.over_ui` (it's over an element that takes drops). See [Drag and Drop](ui.md) |
| `close` | Nothing. It can't be stopped: `shell.on("quit")` follows. `shell.quit()` sends only `quit` |

### Read-Only Fields

| Field | Meaning |
| --- | --- |
| `width`, `height` | Current size in logical pixels. For layout use `shell.ui.width` and `.height` (interface units) |
| `scale` | Display scale (`1.5` at 150%) |
| `initial` | `{ width, height, maximized, fullscreen }` the window opened with |
| `focused`, `tiled`, `resizing` (by the user), `suspended` (it can't be seen), `shown` (it exists) | `true` or `false` |
| `normal_width`, `normal_height` | Size when last neither maximized, fullscreen, nor tiled |
| `bounds_width`, `bounds_height` | Largest size the compositor recommends (`nil` if it doesn't say) |
| `screen_width`, `screen_height` | Logical size of the screen the window is on (`nil` until known) |
| `screen_refresh` | That screen's refresh rate in Hz (`nil` until known, or if it has none) |
| `video_frames` | How video frames reach the interface: `"shared"` (no copy), `"copied"`, or `nil` until known. No `change` event |

- `title`, `floating_size`, `fullscreen`, `maximized`, `on_top`, `keep_awake`, and `transparent` can be read too. Before the window exists, reading gives what it will open with; afterwards `fullscreen`, `maximized`, and `on_top` change once the compositor has done it.
- **Sizes**: Wayland lets an app choose its size only while the window floats. `resize` does nothing while it's maximized, fullscreen, or tiled. An app can't place its window.
- **`keep_awake`** belongs to each plugin: reading gives your own, and the screen stays on while any plugin wants it. A plugin that stops no longer counts. The compositor minds it only while the window can be seen.
- **`on_top`** is what KWin last reported, also when it's changed in KWin's window menu.
- The menu bar in the window isn't part of any of these sizes.

---

## `shell.pointer` & `shell.cursor`

The topmost element under the pointer gets its events. `shell.pointer` hears of everything in the window, and of clicks on the video itself.

```lua
shell.cursor.hide()      -- over the whole window, until show()
shell.cursor.show()

-- Where the pointer is, in logical pixels, and whether it's in the window
local x, y, inside = shell.pointer.x, shell.pointer.y, shell.pointer.inside

-- Anywhere in the window
shell.pointer:on("enter", fn)
shell.pointer:on("leave", fn)
shell.pointer:on("move", fn)
shell.pointer:on("press", "right", fn)
shell.pointer:on("release", "any", fn)
shell.pointer:on("scroll", function(e)
    if not e.over_ui then player.add("volume", -e.dy * 5) end
end)

-- On the video itself, not on the interface
shell.pointer:on("click", fn, { priority = 10 })
shell.pointer:on("double_click", fn)
```

| In the event | What it is |
| --- | --- |
| `e.x`, `e.y` | Where the pointer is, in logical pixels (in an element's own events: interface units, from its top left corner). In `leave` both are 0 |
| `e.over_ui` | It's over an element that takes the pointer, or a popup that covers the window is open |
| `e.button` | The button, for `press`, `release`, `click`, and `double_click` |
| `e.dx`, `e.dy` | Only in `scroll`: 1 for each wheel click, right and down; fractions from a touchpad |

- **Buttons**: `"left"` (if none is named), `"right"`, `"middle"`, `"back"`, `"forward"`, `"other"`, or `"any"`. Only `press`, `release`, `click`, and `double_click` take one.
- **Priority**: `{ priority = n }` goes last, with any event. Higher runs first (`0` if left out), and one that returns `true` keeps lower ones from running.
- **Clicks on the video**: `click` comes when the button is let go, if the pointer was over the video both times and moved at most 6 pixels each way. `double_click` comes with the second press, within mpv's `input-doubleclick-time`, and no second `click` follows. A `click` doesn't wait to see whether another comes: if a double click does something else, delay yours by that time (see `plugins/core/input/pointer.lua`).
- **When the window resizes itself** (a plugin sets its size, or it goes fullscreen or maximized), the compositor may move it under a still pointer without saying so. Until the pointer moves again nothing is hovered, and presses go nowhere.

---

## `shell.keys`

mps has no key bindings of its own. Use `shell.keys.add` for anything someone may want on another key, and `shell.keys.bind` for what's only there for a moment.

### Fixed Bindings (`bind` & `on`)

```lua
local h = shell.keys.bind("Right", function(e)
    if intro_showing then skip_intro() return true end   -- true: lower priorities of this key don't run
end, { repeats = true, priority = 10 })
h:remove()

shell.keys.on("press", function(e) print(e.key, e.text) end)
shell.keys.on("release", function(e) print(e.key) end)
```

- **Options**: `repeats` (runs again while the key is held; `false` if left out) and `priority` (a whole number, `0` if left out; higher runs first).
- The function gets `e.key`, `e.text`, and `e.repeated`. Go by `e.key`: `e.text` is what the key types, which is a control character for `Enter` or `Escape`, and `""` or `nil` for keys that type nothing.
- The focused element and open popups get a key first. `bind`, `add`, and `on` get what they don't use.
- `shell.keys.on` hears every such key, also those with a binding, once per press. What it returns doesn't matter.
- If two plugins bind the same key with the same priority and one of them left it out, the binding made first runs first, and the log says so.

### Keys the User Can Change (`add` & `of`)

Each action is also a setting, `keys.<name>`, so a settings window can list it and give it other keys.

```lua
shell.keys.add("Playback", {   -- the group they're listed under
    { "Mute", "mute", { "m", "VolumeMute" }, action = function() player.cycle("mute") end },
    { "Louder", "volume.up", "Up", repeats = true, action = louder, about = "By 5%", words = "sound" },
    { "Larger Subtitles", "subs.larger", nil, action = larger },   -- no key until the user gives it one
}, { order = 200 })

shell.keys.of("mute")          -- { "m", "VolumeMute" }, or what the user chose
shell.keys.of("other:mute")    -- of a plugin in [dependencies]
shell.settings.observe("keys.mute", function(keys) print(#keys) end)
```

| In an action | What it is |
| --- | --- |
| First, second, third | Its label, its name (letters, digits, `_`, `-`, `.`), and its keys at first: one, a list, or `nil` |
| `action` | The function to run. Required |
| `repeats`, `priority` | As for `bind` |
| `about` | A short description |
| `words` | More words a search finds it by |

The options after the list are `order` (lower comes first) and `about`. A menu item can run an action by its name and shows its key: see [Desktop, Menus & Dialogs](desktop-and-menus.md).

### Key Names

- A name that isn't a key is an error, in `bind` and in `add`.
- **Characters** are written as they're typed: `"m"`, `"S"`, `"?"`. `"Shift+s"` is taken as `"S"`; `"Shift+1"` is an error (write `"!"`).
- **Modifiers** go in front: `"Ctrl+"`, `"Alt+"`, `"Super+"`, and, for keys without a character, `"Shift+"` (`"Ctrl+Shift+Left"`, `"Alt+Enter"`).
- **Named keys**: `Space`, `Enter`, `Escape`, `Tab`, `Backspace`, `Delete`, `Insert`, `Left`, `Right`, `Up`, `Down`, `PageUp`, `PageDown`, `Home`, `End`, `Menu`, `Print`, `Pause`, `F1` to `F24`, `CapsLock`, `NumLock`, `ScrollLock`.
- **Number pad**: `KP0` to `KP9`, `KPEnter`, `KPAdd`, `KPSubtract`, `KPMultiply`, `KPDivide`, `KPDecimal`, `KPEqual`.
- **Media keys**: `MediaPlayPause`, `MediaPause`, `MediaStop`, `MediaNext`, `MediaPrev`, `MediaRewind`, `MediaForward`, `VolumeUp`, `VolumeDown`, `VolumeMute`, and a few more. Some desktops keep these for themselves and send them through the [media controls](desktop-and-menus.md) instead.
- **A modifier on its own** is `Shift`, `Ctrl`, `Alt`, `Super`, or `AltGr`.
- **Anything else** is `Keysym:0x...`, its X keysym number. `src/window/input/keys.rs` has the whole list; `shell.keys.on("press")` tells the name of any key.
- **Mouse buttons**: `MouseMiddle`, `MouseBack`, and `MouseForward` are keys like any other, also with modifiers (`"Ctrl+MouseBack"`) and `repeats`. An element under the pointer that handles that button gets it instead. The left and right buttons can't be bound.

---

## `shell.channel`

Messages between plugins, which share no variables otherwise:

```lua
local chan = shell.channel("myplugin")

local sub = chan:on("state", function(data)
    print(data.active)
end)
chan:send("state", { active = true })
sub:remove()
```

- Any plugin can send and listen on any channel, without naming the other in `[dependencies]`. Name the channel after your plugin. A sender hears its own messages too.
- A message carries one value: a boolean, number, text, list, table with text keys, or `nil`. It arrives as a copy. Functions and elements can't be sent (that's an error).
- Messages arrive in the order they were sent, right after the function that sent them returns, not during `send`.
- Nobody is told what was sent before they listened. Answer a question message, or send your state again on `shell.on("plugins")`, if late plugins need it.
- When several plugins ask for the same thing, send `{ by = "myplugin", on = true }`, so that one plugin's "off" doesn't end another's "on". `core` exports a helper for this: see [`core:claims`](../CORE_PLUGIN.md).
