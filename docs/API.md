# mps Plugin API Reference (`0.1.0`)

Complete reference for the Luau plugin API exposed by **mps**. Every plugin runs in an isolated Luau VM with access to `plugin`, `shell`, `player`, and `require`.

If you are new to building plugins for mps, start with the [Plugin Authoring Guide](GETTING_STARTED.md).

---

## Reference Modules

| Section | Covers |
| --- | --- |
| **[UI, Elements, Layers & Composition](api/ui.md)** | `shell.ui.*`, boxes, text, icons, images, shapes, inputs, popups, Flexbox props, themes, springs/loops/`frame`, scrolling, focus, drag-and-drop, `shell.layers`, `push_subs`, slots, `find`, `style` |
| **[Shaders (WGSL & GLSL)](api/shaders.md)** | `shell.ui.shader`, `MpsInfo`, `Params`, `backdrop` mip levels, `filter`, `layers`, GPU watchdogs, and `player.shaders` |
| **[Window, Input & Channels](api/window-and-input.md)** | `shell.window`, `shell.cursor`, `shell.pointer`, `shell.keys`, and `shell.channel` |
| **[Desktop, Menus & Dialogs](api/desktop-and-menus.md)** | `shell.menu`, `shell.context_menu`, `shell.now_playing` (MPRIS2), `shell.dialog`, and `shell.open` |
| **[Files, Data, Media, HTTP & Settings](api/files-data-and-network.md)** | `shell.fs`, `shell.json`, `shell.toml`, `shell.gzip`, `shell.db` (SQLite), `shell.run`, `shell.clipboard`, `shell.media`, `shell.http`, and `shell.settings` |
| **[Sounds](api/sounds.md)** | `shell.sounds`: sounds for clicks, playback and any other event, `cues` on elements, and music with transitions |
| **[mpv Player Control](api/player.md)** | `player.get/set/observe/on/hook`, `seek`, `frame_step`, `open`, `playlist`, `title`, `chapters`, raw commands, property guards |
| **[Permissions & Trust Model](api/permissions.md)** | `[permissions]`, `trust.toml`, folder/site scoping, redirects, `shell.permissions.*` |

---

## Ground Rules & Sandbox Boundaries

- **Two domains**: `shell` is the mps host (window, UI, input, files, web, desktop); `player` is mpv (playback, properties, tracks, playlist).
- **Minimal Luau stdlib**: Standard `io` is omitted and `os` only keeps `clock`, `date`, `difftime`, and `time`. Disk, network, and external apps go exclusively through `shell` and its permission system.
- **No mpv scripts**: mpv's own script directory and default input bindings are never loaded.
- **One VM per plugin**: Plugins cannot mutate another plugin's Lua globals or variables; communication uses `shell.channel`, UI slots/styles, and isolated `require("plugin:module")` exports.

---

## Plugin Manifest (`plugin.toml`)

Every plugin lives in `~/.config/mps/plugins/<folder>/` (prefix `<folder>` with `.` to disable) and requires a `plugin.toml` alongside `main.lua`.

```toml
name        = "myplugin"
version     = "0.1.0"
exports     = { widgets = "widgets" }             # or ["widgets", "lib.tools"]

# Optional metadata shown in plugin lists
author      = "Your Name"
description = "Short summary of what the plugin does"
icon        = "play_circle"                       # icon name or relative image (png/svg/webp/jpg/avif)
repository  = "https://github.com/you/myplugin"   # its page
issues      = "https://bugs.example.org/myplugin" # where to report bugs, if that isn't the repository

[permissions]                                     # omit completely if none needed
read_files  = true
network     = ["api.example.com", "*.example.org"] # exact hosts, subdomains, or `true` for any

[dependencies]
mps   = "[0.1,0.2)"                               # required: version check against mps
other = { version = "[0.1,)", required = true, order = "after" }
```

`repository` and `issues` are `https://` addresses without `?` or `#`; anything else stops the plugin from loading. Settings interfaces can link to them and look for newer versions. For that, publish each version as a GitHub release tagged with the `version` of `plugin.toml` (`v0.2.0` or `0.2.0`).

### Version Ranges & Dependency Ordering

Version ranges use Forge/NeoForge interval notation:

| Syntax | Meaning |
| --- | --- |
| `[1.0,2.0)` | `1.0.0` inclusive up to `2.0.0` exclusive |
| `[1.0,)` | `1.0.0` or newer |
| `(,2.0]` | Anything up to and including `2.0.0` |
| `[1.2]` | Exact version `1.2.0` (`1.2` normalizes to `1.2.0`; `0.2.0-beta < 0.2.0`) |
| `[1.0,1.2),[1.5,)` | Comma-separated union of ranges |

Every dependency other than `mps` must be a table with all three keys:
- `version`: Version range string.
- `required`: `true` (plugin refuses to load if dependency is missing/disabled/failed) or `false`.
- `order`: `"after"` (dependency loads first), `"before"` (this plugin loads first), or `"auto"` (dependency loads first unless strict ordering requires otherwise).

Circular dependencies or contradictory `"before"`/`"after"` rules prevent affected plugins from loading (logged to `mps.log`).

### Exported Modules (`exports`)

```toml
exports = ["tools"]                         # require("myplugin:tools") -> tools.lua or tools/init.lua
exports = { ui_kit = "ui.kit" }             # alias "ui_kit" -> ui/kit.lua
```

- Each plugin calling `require("other:name")` runs **its own private copy** inside its own Luau VM using its own permissions.
- Inside an exported module, `require("sub")` resolves relative to the *exporting plugin's* folder and dependencies, while `plugin` and `shell` refer to the *calling* plugin.
- Arguments passed to the module chunk (`...`) are `(module_path, exporting_plugin_dir)`.
- Relative module paths (`require("foo")`) resolve locally inside the plugin's own folder (`foo.lua` or `foo/init.lua`).

---

## Plugin Globals & Lifecycle

```lua
-- Global `plugin` metadata (read-only values)
plugin.name       -- string from plugin.toml
plugin.version    -- string from plugin.toml
plugin.dir        -- absolute path to this plugin's folder

-- Entry points
function plugin.load()
    -- Runs before the Wayland window is created (unless hot-enabled while mps is running).
    -- Ideal for shell.window initial sizing, registering settings, layers, slots, and keys.
end

function plugin.unload()
    -- Optional. Elements, layers, handlers, timers, hooks, settings, keys, menus, and
    -- now_playing fields are cleaned up automatically; mpv properties/playlist changes remain.
end
```

### Diagnostics, Paths, Timers & App Control

```lua
print("hello", 42)                  -- logs at "info" level under plugin.name
shell.log.info("started")
shell.log.warn("slow lookup")
shell.log.error("failed to parse")

shell.version                       -- e.g. "0.1.0"
shell.args                          -- array of CLI file/folder/URL arguments passed to mps

shell.paths.plugin                  -- this plugin's install folder (read-only)
shell.paths.config                  -- ~/.config/mps (or $MPS_CONFIG_DIR)
shell.paths.data                    -- ~/.local/share/mps/<plugin> (free read/write)
shell.paths.cache                   -- ~/.cache/mps/<plugin> (free read/write)

local t0 = shell.now()              -- monotonic clock in seconds (number)
local once = shell.after(0.5, fn)   -- one-shot timer after 0.5 s; returns handle with :cancel()
local rep  = shell.every(1.0, fn)   -- repeating timer every 1.0 s; returns handle with :cancel()
once:cancel()

local h1 = shell.on("ready", fn)    -- window exists and is shown (fires immediately after load if hot-loaded)
local h2 = shell.on("plugins", fn)  -- fired after plugins are enabled, disabled, or reloaded
local h3 = shell.on("frame", fn)    -- before each drawn frame: fn({ dt, time }) (prefer el:on("frame"))
local h4 = shell.on("quit", fn)     -- mps is about to close
h1:remove()

shell.quit()                        -- requests clean application shutdown
```

- **Callback errors**: An error in `plugin.load()` aborts loading and unloads the plugin. Errors in later callbacks/handlers are written to `~/.config/mps/mps.log` without crashing mps or other plugins.

---

## Managing Plugins at Runtime (`shell.plugins`)

Plugins can inspect, toggle, and reload plugins in `~/.config/mps/plugins/` at runtime without special permissions (subject to dependency safety rules):

```lua
for _, p in shell.plugins.list() do
    print(p.name, p.folder, p.state, p.why)
end

shell.plugins.enable("other")       -- removes leading dot from folder and loads it
shell.plugins.disable("other")      -- runs unload(), cleans up, adds leading dot to folder
shell.plugins.reload("other")       -- restarts "other" and dependents cleanly
shell.plugins.newer("0.10.0", "0.9.1")  -- true: the first comes after the second (nil: one is no version)
```

| Field on `shell.plugins.list()` entries | Meaning |
| --- | --- |
| `name`, `folder` | Plugin name and folder name (including leading `.` when disabled) |
| `state` | `"loaded"`, `"disabled"`, `"not_loaded"` (bad manifest / missing dep), or `"error"` (failed during `load`) |
| `why` | Single-line reason when not loaded, or `nil` |
| `errors` | Runtime error count logged since the plugin last started |
| `needs` | Array of required dependencies currently missing or incompatible |
| `can_enable` | `true` if disabled, manifest is valid, and all required dependencies are running |
| `can_disable` | `true` if running and neither the calling plugin nor any of its transitive requirements |
| `version`, `author`, `description`, `icon` | From `plugin.toml` (`icon` resolves relative files to readable full paths) |
| `repository`, `issues` | Addresses from `plugin.toml`, without a `/` at the end |
| `dependencies` | List of `{ name, version, required, order }` entries (`mps` has `required = true`, `order = nil`) |
| `exports` | List of exported module names |
| `permissions` | Declared permissions map (`true` or array of host patterns for `network`) |

**Dependency cascade rules**:
- Disabling a plugin stops it and every plugin that requires it (in reverse load order), and reloads optional (`required = false`) dependents without it.
- Enabling a plugin loads it, reloads dependents and anything declared with `order = "before"`, and notifies everyone via `shell.on("plugins")`.
- A plugin **cannot** disable itself or any plugin it depends on (`can_disable == false`).

---

## Runtime Watchdogs & Resource Limits

mps runs all Luau callbacks cooperatively on the host thread, guarded by strict runtime watchdogs:

| Resource | Limit | On Violation |
| --- | --- | --- |
| **Single callback duration** | `5 s` (without time spent waiting for permission prompts, mpv or files) | Interrupts it, even inside `pcall`, and stops the plugin (`state` is `"error"`) |
| **Rolling busy budget** | `5 s` in any `10 s` | Stops the plugin, so a busy timer cannot starve the others |
| **Luau heap memory** | `512 MiB` per plugin | Stops the plugin |

A stopped plugin stays on: it loads again at the next start, or with `shell.plugins.reload`. Each plugin's longest call, busiest 10 seconds and most memory are in `mps.log` after mps closes.
