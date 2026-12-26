<p align="center">
  <img src="docs/images/banner.png" alt="mps, the Media Player Shell" width="100%">
</p>

<p align="center">
  <strong>A native Wayland media player around mpv that you build out of Luau plugins.</strong>
</p>

<p align="center">
  <a href="#install">Install</a> •
  <a href="#your-first-plugin">Your First Plugin</a> •
  <a href="docs/GETTING_STARTED.md">Plugin Guide</a> •
  <a href="docs/API.md">API Reference</a> •
  <a href="docs/DEVELOPMENT.md">Architecture</a>
</p>

---

**mps** (*Media Player Shell*) puts [mpv](https://mpv.io) inside a GPU-accelerated Linux/Wayland window and intentionally stops there. Out of the box, the binary renders video, audio, and subtitles—with **zero** built-in buttons, keybindings, menus, or opinions.

Every piece of functionality—from a single pause key to a full series browser or music library—comes from sandboxed plugins written in [Luau](https://luau.org).

<p align="center">
  <img src="docs/images/player.webp" alt="A film playing in mps: chapters on the seek bar, and subtitles that keep clear of the controls" width="100%">
</p>

> [!NOTE]
> mps is at version `0.1.0`. The plugin API is usable today, though signatures may still evolve before `1.0`.

## Why Build on mps?

If you have ever wanted to design a media player from scratch—or customize how playback feels—without compiling C++ or wrestling GTK/Qt widget hierarchies, mps handles the low-level media engine while your Luau code owns the experience:

- **mpv playback engine**: Hardware decoding, formats, subtitles, audio devices, any mpv option, and GLSL video shaders.
- **GPU-drawn UI engine**: Flexbox layout, smooth transitions and spring animations, frosted backdrop blur, scrolling, focus/text input, popups, SVG path morphing, and custom WGSL interface shaders—rendered via `wgpu` and Vello on Vulkan (with automatic OpenGL fallback).
- **Subtitle-aware render layers**: Stack plugin UI below the video, between video and subtitles, or above both dual subtitle tracks (`subs-1`, `subs-2`), with automatic subtitle collision avoidance (`push_subs`).
- **Composable plugins**: Plugins run in isolated Luau VMs and collaborate safely through UI slots, named element styling, exported Luau modules, and channels.
- **Explicit capability security**: Plugins must declare risky capabilities in `plugin.toml` and ask the user in a native desktop dialog, for one website or one folder at a time.
- **Desktop integration**: Native MPRIS2 media controls (`shell.now_playing`), KDE Global Menu / GTK4 / Qt6 menu bars, xdg-desktop-portal file dialogs, drag-and-drop, and live system dark/light detection.

<table>
  <tr>
    <td width="50%"><img src="docs/images/films.webp" alt="A film library with posters"></td>
    <td width="50%"><img src="docs/images/albums.webp" alt="A music library with album covers"></td>
  </tr>
  <tr>
    <td align="center">A film library</td>
    <td align="center">A music library</td>
  </tr>
  <tr>
    <td width="50%"><img src="docs/images/lyrics.webp" alt="A song playing, with synced lyrics"></td>
    <td width="50%"><img src="docs/images/hello.webp" alt="The 30-line starter plugin from this README, playing a film"></td>
  </tr>
  <tr>
    <td align="center">Synced lyrics</td>
    <td align="center">The 30-line <code>hello</code> plugin <a href="#your-first-plugin">from the guide below</a></td>
  </tr>
</table>

<p align="center"><sub>All of it is drawn by plugins; except for <code>hello</code>, they aren't published yet. <a href="#picture-credits">Picture credits</a></sub></p>

---

## Install

mps targets **Linux with Wayland** (developed and tested on KDE Plasma 6; Vulkan or OpenGL 3.3+). Any graphics chip will do, also one built into the processor. Without one it runs through Mesa's `llvmpipe`, but playing a 1080p video then takes about 4 processor cores.

### 1. System Prerequisites

On **Arch Linux**:

```sh
sudo pacman -S --needed git rust pkgconf mpv sqlite qt6-base
```

On **other distributions**, install Rust, C/C++ compilers, `pkg-config`, and development headers for:
- **mpv** `>= 0.42` (`libmpv` client API 2.6+)
- **FFmpeg** `>= 8.0` (`libswscale >= 8.10`, `libavcodec`, `libavformat`, `libavutil`, `libswresample`)
- **libass** `>= 0.17.4`
- **fontconfig**, **SQLite 3**, **D-Bus**, and **xkbcommon**
- *Optional*: **Qt 6** (`qt6-base`) for native Qt permission prompts and in-window menu bars (automatically falls back to **GTK 4** if Qt 6 dev files are absent at build time)

### 2. Build and Install

```sh
git clone https://github.com/SignaLost/mps
cd mps
```

To install `mps`, its desktop entry and its icon into `~/.local`, and the small starter plugin [`core`](plugins/core/README.md) into `~/.config/mps/plugins` (only if that folder doesn't exist yet):

```sh
./packaging/install.sh
```

Or build/install only the `mps` binary into `~/.cargo/bin`:

```sh
cargo install --path . --locked
```

---

## Running mps & Starter Example (`core`)

Pass files, folders, URLs, or standard mpv flags directly on the command line:

```sh
mps video.mkv                           # play a single file
mps ~/Music/Album/*.flac                # open multiple files as a playlist
mps --start=1:30 --volume=60 video.mkv  # pass mpv options directly
```

With **no plugins installed**, `mps` opens a clean window and plays the file you gave it—with no controls, menus, or keybindings of its own.

To give you a working starting point (and a concise reference implementation), the repository includes **`plugins/core`**: a lightweight, self-contained example plugin that provides everyday playback keys, mouse controls, a minimal progress bar, desktop menus, and MPRIS metadata. You can keep it, build other plugins on top of it, modify it, or disable/delete it completely to build an experience from zero. See [Using & Replacing `core`](docs/CORE_PLUGIN.md).

---

## Your First Plugin

Plugins live in `~/.config/mps/plugins/<name>/` and need just two files: a `plugin.toml` manifest and a `main.lua` entry point.

### 1. Create the Manifest

`~/.config/mps/plugins/hello/plugin.toml`

```toml
name        = "hello"
version     = "0.1.0"
description = "Basic playback keys and a frosted progress bar"

[dependencies]
mps = "[0.1,0.2)"
```

### 2. Write the Plugin

`~/.config/mps/plugins/hello/main.lua`

```lua
local ui = shell.ui

function plugin.load()
    -- Keyboard shortcuts
    shell.keys.bind("Space", function() player.cycle("pause") end)
    shell.keys.bind("Left",  function() player.seek(-5) end)
    shell.keys.bind("Right", function() player.seek(5) end)
    shell.keys.bind("f",     function() shell.window.fullscreen = not shell.window.fullscreen end)
    shell.keys.bind("q",     shell.quit)

    -- Frosted overlay bar positioned above both subtitle tracks
    local layer  = shell.layers.add("hello", { above = "subs-2" })
    local title  = ui.text{ size = 15, weight = 600, color = "#ffffff" }
    local played = ui.box{ width = "0%", height = 4, radius = 2, fill = "#ff9d5c" }

    ui.box{
        parent = layer,
        position = "absolute", left = 24, right = 24, bottom = 24,
        direction = "column", gap = 12, padding = { 14, 18 }, radius = 16,
        fill = "#14161ccc", backdrop_blur = 24, push_subs = true,
        children = {
            title,
            ui.box{ height = 4, radius = 2, fill = "#ffffff30", children = { played } },
        },
    }

    -- Stay in sync with mpv
    player.observe("media-title", function(t) title.text = t or "" end)
    player.observe("percent-pos", function(p) played.width = (p or 0) .. "%" end)
end
```

Run `mps video.mkv`: `Space` pauses, arrows seek, `f` toggles fullscreen, `q` quits, and subtitles automatically lift above your bar.

To share a plugin, add `repository = "https://github.com/you/hello"` to its `plugin.toml`. Interfaces can then link to its page, take bug reports there, and tell users about new releases.

### Adding Interactive Buttons & Web Requests

Add pointer hover/spring feedback to any box:

```lua
local mute = shell.ui.box{
    parent = layer, position = "absolute", right = 24, top = 24,
    padding = { 8, 14 }, radius = 12, cursor = "pointer",
    fill = "#14161ccc", hover = { fill = "#2a2e3acc" }, pressed = { scale = 0.94 },
    transition = { fill = 0.15, scale = { spring = 0.25, bounce = 0.3 } },
    children = { shell.ui.text{ text = "Mute", size = 14, color = "#ffffff" } },
}
mute:on("click", function() player.cycle("mute") return true end)
```

To make HTTP requests, declare the allowed domains in `plugin.toml`—mps automatically prompts the user on first use:

```toml
[permissions]
network = ["api.tvmaze.com"]
```

```lua
shell.http.request("https://api.tvmaze.com/singlesearch/shows?q=firefly", function(res, err)
    if not res then return print("Request failed:", err) end
    local show = shell.json.decode(res.body)
    print(show.name, show.premiered)
end)
```

---

## Configuration & Files

| Path | Purpose |
| --- | --- |
| `~/.config/mps/config.toml` | Settings for mps itself, and [mpv's options](https://mpv.io/manual/stable/#options). mpv's own `~/.config/mpv` is intentionally not read |
| `~/.config/mps/plugins/` | Installed plugins. Prefix a folder with `.` (e.g., `.hello`) to disable it |
| `~/.config/mps/trust.toml` | Remembered permission grants/denials (unreadable and unwritable by plugins) |
| `~/.local/share/mps/<plugin>/` | Persistent plugin settings (`settings.json`), SQLite databases, and private data |
| `~/.cache/mps/` | Disposable plugin caches and the shared WebP frame/thumbnail cache (`pictures.db`) |
| `~/.config/mps/mps.log` | Full log from the latest run (mpv warnings, plugin load failures, runtime errors) |

Example `~/.config/mps/config.toml` (all of it is optional):

```toml
graphics = "auto"      # what draws the interface: "auto", "opengl" or "vulkan"
video_direct = true    # false: always draw the window, also when there's only the video to show

[mpv]
hwdec = "auto-safe"
alang = ["ja", "en"]
slang = "en"
sub-font-size = 44
osd-bar = false
```

- **Order**: options are set in the order they're written, so put `profile` before what should differ from it.
- **An mpv file**: `include = "~/.config/mpv/mpv.conf"` reads the options and profiles in one.
- **One run**: `mps --hwdec=no video.mkv` wins over the file.
- **Mistakes** are in the log, as are options that mps always sets itself (such as `vo`).

---

## Documentation

| Guide | What You'll Find |
| --- | --- |
| **[Plugin Authoring Guide](docs/GETTING_STARTED.md)** | Mental model, layers, UI layout, animations, input, mpv timing, and plugin composition |
| **[Plugin API Reference](docs/API.md)** | Hub for `plugin.toml`, lifecycle, watchdogs, and every `shell.*` / `player.*` module |
| **[Starter `core` Plugin](docs/CORE_PLUGIN.md)** | How the small example plugin works and how to extend or replace it |
| **[Development & Architecture](docs/DEVELOPMENT.md)** | Rust/Wayland/render internals, minimum dependencies, testing flags, and headless input scripting |

---

## Built With

mps is built on [mpv](https://mpv.io), [FFmpeg](https://ffmpeg.org), [libass](https://github.com/libass/libass), [Luau](https://luau.org), [wgpu](https://wgpu.rs), [Taffy](https://github.com/DioxusLabs/taffy), [HarfRust](https://github.com/harfbuzz/harfrust), and [Vello](https://github.com/linebender/vello).

## License

mps is free software under the [GNU General Public License](LICENSE), version 3 or later. The fonts in this repository have licenses of their own, kept beside them.

### Picture Credits

The films in the screenshots are Blender's open movies: [*Sprite Fright*](https://studio.blender.org/films/sprite-fright/), [*Charge*](https://studio.blender.org/films/charge/), [*Spring*](https://studio.blender.org/films/spring/) (cropped) and [*Cosmos Laundromat*](https://studio.blender.org/films/cosmos-laundromat/) under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/); [*Tears of Steel*](https://mango.blender.org), [*Sintel*](https://durian.blender.org) and [*Big Buck Bunny*](https://peach.blender.org) under [CC BY 3.0](https://creativecommons.org/licenses/by/3.0/). © Blender Foundation.

The bands and albums are made up. Their covers are details of works in the public domain, by Klee, Friedrich, Haeckel, Marc, Kuindzhi, Monet, Hokusai and Whistler.

<p align="center">
  <br>
  <img src="docs/images/icon.svg" width="32" alt="mps">
</p>
