# Plugin Authoring Guide

This guide explains how **mps** plugins work: how your Luau code talks to the window, draws around the video and subtitles, controls mpv, and works together with other plugins.

For exact signatures and property tables, keep the [Plugin API Reference](API.md) open beside it.

---

## 1. Mental Model: Two Globals (`shell` and `player`)

Every plugin runs in its own **Luau** state, without Lua's `io` library or `os.execute`. Nearly everything goes through two globals:

| Global | Is | Examples |
| --- | --- | --- |
| **`shell`** | mps itself: the window, interface, input, timers, files, SQLite, HTTP, settings, menus, media controls | `shell.ui.box`, `shell.layers.add`, `shell.keys.bind`, `shell.http.request` |
| **`player`** | mpv | `player.observe`, `player.seek`, `player.open`, `player.frame_step` |

Besides those there are `plugin` (your plugin's name, version and folder, and its `load` and `unload`), `require` and `print` (into the log).

**You never redraw anything yourself.** You make a tree of elements once, and change properties such as `text`, `width` or `opacity` when something happens. mps lays them out, runs animations at the screen's refresh rate, and redraws what changed.

---

## 2. How Layers Wrap Video and Subtitles

There is no root element that all plugins share. Everything is drawn in named **render layers**, from bottom to top:

```
  Top
  ┌────────────────────────────────────────────────┐
  │  Plugin layers added with { above = "subs-2" } │  ← control bars, panels, menus
  ├────────────────────────────────────────────────┤
  │  subs-2 (mps's own)                            │  ← the second subtitle track
  ├────────────────────────────────────────────────┤
  │  subs-1 (mps's own)                            │  ← the first subtitle track
  ├────────────────────────────────────────────────┤
  │  Plugin layers added with { below = "subs-1" } │  ← shades behind the subtitles
  ├────────────────────────────────────────────────┤
  │  video (mps's own)                             │  ← mpv's picture
  ├────────────────────────────────────────────────┤
  │  Plugin layers added with { below = "video" }  │  ← what shows in the letterbox bars
  └────────────────────────────────────────────────┘
  Bottom
```

```lua
local ui = shell.ui
local hud = shell.layers.add("myplugin.hud", { above = "subs-2" })
```

> [!TIP]
> `push_subs = true` on a bar or panel moves subtitle lines that would run into it out of its way while it shows. Lines the subtitle file places itself (`\pos`, `\move`) stay where they are.

---

## 3. Plugin Structure & Lifecycle

Each plugin is a folder in `~/.config/mps/plugins/`:

```
~/.config/mps/plugins/myplugin/
├── plugin.toml      # name, version, dependencies, permissions, exports
├── main.lua         # run when the plugin loads
└── lib/             # optional modules of your own: require("lib.tools")
```

A dot in front of the folder's name (`.myplugin`) turns the plugin off.

```toml
# plugin.toml
name        = "myplugin"
version     = "0.1.0"
description = "Shows the time that's left"
repository  = "https://github.com/you/myplugin"   # optional: its page
issues      = "https://bugs.example.org/myplugin" # optional: where to report bugs, if not there

[dependencies]
mps = "[0.1,0.2)"                                 # required: the mps versions it works with
```

```lua
-- main.lua
local ui = shell.ui

function plugin.load()
    local layer = shell.layers.add("myplugin", { above = "subs-2" })
    local label = ui.text{ parent = layer, position = "absolute", right = 20, top = 20, size = 16 }
    player.observe("time-remaining", function(t)
        label.text = t and string.format("%d min left", math.ceil(t / 60)) or ""
    end)
end
```

`repository` and `issues` are `https://` addresses without `?` or `#`; anything else keeps the plugin from loading. `shell.plugins.list()` gives them to other plugins, and `shell.plugins.newer("0.10.0", "0.9.1")` tells whether the first version is the newer one (`nil` if one of them isn't a version).

### Lifecycle Timeline

```
mps starts ─▶ reads each plugin.toml ─▶ puts the plugins in order by their dependencies
                                        │
                                        ▼
  main.lua runs, then plugin.load(), BEFORE the window opens
  • the window's first size, title and fullscreen state
  • settings, keys, layers, slots
                                        │
                                        ▼
  The window opens: shell.on("ready", fn)
                                        │
                                        ▼
  Playback and interface events
                                        │
                                        ▼
  Turned off, loaded again, or mps quits ─▶ plugin.unload(), if there is one
  (elements, layers, timers, hooks, keys and menus are removed for you)
```

- **Turned on later**: when your plugin is turned on while mps is running, `shell.window.shown` is already `true` in `plugin.load()`, and `"ready"` comes right after it.
- **What you set in mpv stays** when your plugin stops: put it back in `plugin.unload()` if it shouldn't.
- **Errors**: an error in `main.lua` or `plugin.load()` stops the plugin. One in a later callback is logged with your plugin's name, and the plugin goes on. The log is `~/.config/mps/mps.log`, written anew by each run.

---

## 4. Laying Out Interfaces & Themes

Layout is flexbox (`taffy`), measured in **interface units**: logical pixels divided by `shell.ui.scale`. Place things with insets (`left = 20, right = 20`), percentages, or `shell.ui.width` and `shell.ui.height`, never with `shell.window.width` and `.height`: those are logical pixels, and off at any other interface scale.

### Named Theme Colors

Use names from the theme (`"panel"`, `"text"`, `"accent"`, `"controls"`) rather than hex codes everywhere:

```lua
shell.ui.theme:set{
    panel    = "#14161c",
    text     = "#ffffff",
    controls = "#ffffff",
    accent   = "#f47521",
}

local card = shell.ui.box{
    parent = hud,
    fill   = "panel/85",      -- 85% opacity
    radius = 16,
    padding = 12,
    border = 1,
    border_color = "text/12",
    children = {
        shell.ui.text{ text = "Now Playing", size = 16, weight = 600 }, -- "text" unless it's given a color
    },
}
```

The theme is shared by all plugins. If another plugin you depend on sets these colors (as `core` does), use its names instead of setting them again. A name nothing sets is drawn magenta.

After `shell.ui.theme:set({ accent = "#3b82f6" }, 0.3)`, every fill, text, border, shadow, gradient stop and shader color that uses `"accent"` glides to the new one in 0.3 seconds.

An element can have colors of its own for everything in it (`theme = { panel = "#f4f4f6", text = "#1c1c1e" }`), and `shell.ui:on("color_scheme", fn)` tells when the desktop changes between dark and light.

### Conditional Children Without `nil` Traps

A `nil` in a list ends it (`{ a, cond and b or nil, c }` can lose `c`). In `children`, use `false`, which is left out:

```lua
children = {
    icon,
    show_badge and badge,   -- fine when show_badge is false (not nil)
    label,
}
```

> [!WARNING]
> Elements you get from `ui.find`, `:children()` or events can be compared (`el_a == el_b`), **but as table keys two handles to the same element are different**. Key tables by `el.id` (`map[el.id] = ...`).

---

## 5. States, Transitions & Motion Tiers

Say how an element looks while it's hovered, pressed or focused, and mps switches and animates it without calling your code:

```lua
-- icons need a font with ligature names, added once as "icons" (core brings one)
shell.ui.fonts.add{ family = "icons", file = "fonts/material-icons-round.otf" }

local btn = shell.ui.box{
    parent = hud,
    width = 40, height = 40, radius = 20,
    align = "center", justify = "center", cursor = "pointer",
    fill = "transparent",
    hover   = { fill = "controls/14", scale = 1.05 },
    pressed = { fill = "controls/24", scale = 0.90 },
    transition = {
        fill  = 0.12,
        scale = { spring = 0.25, bounce = 0.3 },
    },
    children = { shell.ui.icon{ icon = "play_arrow", color = "controls" } },
}
btn:on("click", function() player.cycle("pause") return true end)
```

How much moves is the user's choice, in `shell.ui.motion`:
- `"full"`: everything moves as you said.
- `"less"`: springs don't bounce, and loops stand still. mps does that for you; leave out one-off flourishes of your own (a shake, a spin) unless it's `"full"`.
- `"none"`: every change is there at once.

For something no transition describes (a visualizer, physics), use `el:on("frame", fn)` rather than `shell.on("frame", fn)`: an element's stops by itself while the element is hidden, faded out or scrolled out of sight.

---

## 6. Controlling mpv & Avoiding Timing Pitfalls

`player.get` and the calls that change something wait until mpv has a moment for them. That's quick while it plays, but can take **up to a frame of the video (about 40 ms)** while it seeks, and your plugin does nothing else meanwhile.

1. **Observe, don't ask**: keep `duration`, `pause`, `volume` and the like from `player.observe(name, fn)`, rather than calling `player.get` at every change of `time-pos` or move of the pointer.
2. **Mind the order when a file loads**: observed values come a little later than events.
   - `start-file` event: the observed `path` is still the *last* file's.
   - `on_load` hook: `path` and `playlist` are the *new* file's; `duration` and `chapter-list` aren't there yet.
   - `on_preloaded` hook and `file-loaded` event: `player.get("duration")` and `player.get("chapter-list")` give the new ones; observers hear them right after `file-loaded`.
3. **Open many files at once**: give `player.open` a list of paths. One call for each takes far longer.
4. **Don't seek at every move of a dragged seek bar**: send one `"keyframes"` seek, and the next once `playback-restart` says mpv is there. Seek `"exact"` when it's let go.

---

## 7. Making Plugins Work Together

Each plugin has its own Lua state. To build on another one:

1. **Declare it in `plugin.toml`**, always with all three keys:
   ```toml
   [dependencies]
   mps   = "[0.1,0.2)"
   other = { version = "[0.1,)", required = true, order = "after" }
   ```
   `order = "after"` loads `other` first, so its slots, named elements and modules are there in your `plugin.load()`.
2. **Put elements in its slots**: if it has made one with `ui.slot("controls.right", box)`, you add to it with `ui.slot("other:controls.right"):add(my_btn, { order = 150 })`.
3. **Restyle it, or take over a click, without editing it**:
   - `shell.ui.style("other:controls", { radius = 24 })` lies over what the plugin sets, and takes functions too: `opacity = function(own) return own * 0.8 end`.
   - `shell.ui.find("other:controls.play", function(el) ... end)` gives you the element, for a handler that runs before its own (`{ priority = 10 }`) or to put it somewhere else.
4. **Share code (`exports`)**: with `exports = ["times"]` in its `plugin.toml`, others can call `require("other:times")`. Each plugin gets **a copy of its own**, run with its own permissions; what the module keeps in variables isn't shared.
5. **Send messages (`shell.channel`)**: `shell.channel("myplugin"):send("event", data)`, heard with `:on("event", fn)`. The data is plain: numbers, strings, booleans and tables of them.

---

## 8. Working Cleanly With Permissions

What could do harm needs two things: your plugin says in `[permissions]` that it may want it, and the user allows it when it's first used. What isn't listed is refused without asking.

```toml
[permissions]
read_files = true
network    = ["api.example.com", "*.example.org"]
```

- **List the websites** instead of `network = true` when you know them: it says exactly what your plugin wants. `"*.example.org"` is everything under `example.org`, but not `example.org` itself.
- **Look before optional work**: `shell.permissions.allowed("network", url)` never asks. It gives `true`, `false`, or `nil` if using it would ask. Fetch what's only nice to have when it's `true`.
- **Ask for several at once**: `shell.permissions.ask("network", { host1, host2 })` lists them in one question (at most 12). With `shell.permissions.add(plugin.name, "read_files", fn)` the user picks a folder in the desktop's dialog, which allows it.
- **What needs no question**: your `shell.paths.data` and `shell.paths.cache` folders, `shell.db`, reading your plugin's folder and those of its dependencies, and what the user opened, dropped or picked in a `shell.dialog`.

More in [Permissions](api/permissions.md).

---

## Next Steps

- The **[API Reference](API.md)** has every call and property, by topic.
- [`plugins/core/`](../plugins/core/README.md) ([its guide](CORE_PLUGIN.md)) is a complete plugin to read, change or replace.
- **[Development & Architecture](DEVELOPMENT.md)** has the `MPS_*` switches for testing, and how mps is built.
