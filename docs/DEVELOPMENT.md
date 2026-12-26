# Development & Architecture

Technical reference for building, testing, and contributing to **mps**.

---

## Building & Running Tests

```sh
cargo build --release --locked
cargo test --release --locked
./target/release/mps --start=1:30 video.mkv
```

Tests are in the file they test (`#[cfg(test)]`). mps passes every `--option=value` on to mpv; `--` ends the options.

### Dependencies & Minimum Versions

mps needs Linux, Wayland, Rust, a C and a C++ compiler, `pkg-config`, fontconfig, SQLite 3, D-Bus, `xkbcommon`, and the libraries below. Permission prompts and the menu bar in the window use **Qt 6**, built in if `pkg-config` finds `Qt6Widgets`, or **GTK 4**, loaded when it's needed. mps starts without either.

| Library | Minimum Version | Checked | Used for |
| --- | --- | --- | --- |
| **FFmpeg** | `8.0` (`libswscale` 8.10.100; `libavcodec` 60.30.100 and `libavutil` 57.42.100 would do) | `build.rs` | Picture subtitles (PGS, DVD), embedded fonts, media info, pictures from media files, and sounds and music (`libswresample`) |
| **libass** | `0.17.4` | `build.rs` | Drawing text subtitles |
| **mpv** | `0.42` (`libmpv` client API `2.6`) | At start | Playback: demuxing, decoding, audio, and drawing the video |

### Graphics Backends

- **Interface**: drawn with **Vulkan** (`wgpu`; `vello_gpu` draws the outlines of letters and shapes). If no graphics card's Vulkan can draw to the window, mps uses **OpenGL** and the log says why.
- **Video**: mpv draws each frame with OpenGL 3.3 into one of four images shared with the interface, without copying: DMA-BUFs with Vulkan (in a layout Vulkan, OpenGL and the compositor all take, linear if there's no other), EGL images with OpenGL. If sharing fails, frames are copied through memory.
- **Software OpenGL** (Mesa's `llvmpipe` or `softpipe`): frames for a Vulkan interface are copied, and mpv doesn't get the Wayland display, so there's no hardware decoding.

---

## Architecture & Threading Model

mps draws everything into the window's **one Wayland surface**: video, both subtitle tracks, and all plugin layers go into the same picture, at most once per monitor refresh. (The menu bar in the window has a surface of its own, above it. And while there's nothing to show but the video, the compositor gets mpv's image as it is, on a subsurface over the window, and mps draws nothing.)

```
  ┌───────────────────────────────┐   input, window state   ┌───────────────────────────────┐
  │          main thread          │ ──────────────────────► │            plugins            │
  │  Wayland events, the window,  │                         │  every plugin's Luau VM, one  │
  │  when frames were shown       │ ◄────────────────────── │  callback at a time; layout,  │
  └───────────────────────────────┘   what plugins ask of   │  permissions                  │
                                      the window            └───────▲───────────────┬───────┘
  ┌───────────────────────────────┐   events, properties            │               │
  │          mpv-events           │ ────────────────────────────────┘               │ display list
  │  what mpv tells               │ ──────────────┐                                 │
  └───────────────────────────────┘               ▼                                 ▼
  ┌───────────────────────────────┐   ┌───────────────────────┐     ┌───────────────────────────────┐
  │             video             │   │       subtitles       │     │           interface           │
  │  mpv's OpenGL renderer draws  │   │  libass and FFmpeg    │ ──► │  wgpu and shaders             │
  │  frames into shared images    │   │  draw the lines       │     │  compose and present          │
  └───────────────┬───────────────┘   └───────────────────────┘     └───────────────▲───────────────┘
                  └─────────────────────────────────────────────────────────────────┘ frames
```

- **While mps starts**, plugins load beside the graphics card and the Wayland window being set up, and up to three `compile` threads turn the plugins' Luau files into bytecode ahead of them.
- **More threads** run while they're needed: files, web requests, pictures from media files, dialogs, opening other apps, the menu bar, media controls, and keeping the window on top. One follows whether the desktop is dark or light, and one watches for plugins that run too long.
- **Two helper processes** are copies of mps that load Qt or GTK, so a toolkit never runs in the player itself: `--mps-prompt` shows a permission prompt (plugins wait for the answer), and `--mps-menu-bar` draws the menu bar in the window.
- **Audio follows the picture**: mps measures how late frames reach the screen (`wp_presentation`) and adds that to mpv's `audio-delay`.

### Source Directory Map

| Path | Responsibility |
| --- | --- |
| `src/main.rs` | The start: command line, mpv's options, the window, the threads, and the Wayland event loop |
| `src/app/` | The log (`println!` and `eprintln!` go to the terminal and to `mps.log`), mps's folders, and `config.toml` |
| `src/mpv/` | libmpv: commands, properties, and its events |
| `src/video/` | mpv's frames: shared (`share.rs`) or copied (`copy.rs`), shown as they are (`direct.rs`), their place while the window resizes (`place.rs`), A/V sync (`sync.rs`) |
| `src/render/` | The interface thread: composes the layers and presents each picture, with Vulkan or OpenGL (`card.rs`, `gl.rs`) |
| `src/subs/` | Subtitles: the thread, libass (`ass.c`), picture subtitles (`pics.rs`, `pics.c`), making room for `push_subs` |
| `src/ui/` | The elements plugins build, text, and slots (`test_font/` is only for tests) |
| `src/ui/look/` | Colours, animations, sizes that move |
| `src/ui/layout/` | Layout (Taffy), scrolling, layers, popups |
| `src/ui/input/` | Focus, what's under the pointer, text fields |
| `src/ui/draw/` | The display list, painting (`canvas.rs` records rectangles, `flat.rs` draws them in one pass, `sheet.rs` keeps letters and shapes), pictures, `backdrop`, shaders (slow ones are drawn smaller, then turned off) |
| `src/host/` | The plugin host: its loop, messages, and state |
| `src/host/api/` | The Luau globals, a file or folder for each area (`player/`, `ui/`, `files/`) |
| `src/host/plugins/` | Finding, ordering, and loading plugins, `plugin.toml`, `require`, compiling (`code.rs`), limits on time and memory (`watchdog.rs`) |
| `src/host/input/` | Pointer, keys, and drops handed to elements and plugins |
| `src/host/trust/` | What holds against plugins: permissions, paths, networks, mpv's unsafe options |
| `src/window/` | The Wayland window: sizes and states, clipboard, drops, keeping the screen on, keeping on top |
| `src/window/input/` | Keyboard, pointer, key names, input methods, `MPS_TEST_INPUT` |
| `src/desktop/` | The desktop's portal, file dialogs, opening other apps, dark or light, media controls (MPRIS2) |
| `src/menu_bar/` | The menu bar for the desktop to show (`com.canonical.dbusmenu`) |
| `src/menu_bar/in_window/` | The menu bar in the window: the Qt or GTK helper, and a small compositor for it |
| `src/prompt/` | The permission prompt (Qt or GTK). Yes can't be pressed for its first 600 ms |
| `src/media/` | Media files read beside mpv with FFmpeg (`read.c`), the pictures kept on disk (`pictures.db`, 256 MiB at most), and sounds and music (`sounds/`) |
| `.cargo/config.toml` | Builds Luau without its assertions |
| `build.rs` | Compiles the C and C++ files, which are beside the Rust that uses them |
| `packaging/` | The installer (`install.sh`), the desktop entry, and the icon |
| `plugins/core/` | The starter plugin |

---

## Test & Debug Environment Variables

What mps prints also goes to `~/.config/mps/mps.log`, written anew by each run.

| Variable | Value | Behavior |
| --- | --- | --- |
| `MPS_CONFIG_DIR` | A folder | Used instead of `~/.config/mps` (`plugins/`, `config.toml`, `trust.toml`) |
| `MPS_VIDEO_SHARE` | `copy` | Copies video frames through memory instead of sharing them |
| `MPS_VIDEO_DIRECT` | `off` \| `on` | `video_direct` in `config.toml`, for this run: `off` always draws the window, also when there's only the video to show |
| `MPS_GRAPHICS` | `opengl` \| `vulkan` | `graphics` in `config.toml`, for this run: draws the interface only with that. Add `LIBGL_ALWAYS_SOFTWARE=1` to try Mesa's software OpenGL |
| `MPS_NO_WL_DISPLAY` | `1` | Doesn't give mpv the Wayland display (no hardware decoding) |
| `MPS_STATS` | `1` | Every 2 s, prints the frames per second of the video and the interface, the video's slowest draw (mpv's wait for the frame's time included, so about one frame is normal), and the interface's longest gap between pictures. Also prints when the video's images go to the compositor as they are and when the window is drawn again, how late frames reach the screen every 50 frames, every 100 subtitle drawings how many were new and how many came too late, and what each step of a picture takes of the graphics card, shaders by name (where the driver can time them) |
| `MPS_MENU_BAR` | `qt` \| `gtk` \| `off` | Draws the menu bar in the window only with that toolkit, or not at all |
| `MPS_PROMPT_TOOLKIT` | `qt` \| `gtk` \| `none` | Shows permission prompts only with that toolkit. `none`: shows none, and each counts as No |
| `MPS_TEST_LAYER` | `1` | Draws moving test shapes, one of them at the pointer |
| `MPS_TEST_INPUT` | A script, below | Plays input into mps instead of the real pointer's |

### Scripting Input With `MPS_TEST_INPUT`

Steps are separated by commas. Each begins with the seconds since the window opened:

```sh
MPS_TEST_INPUT="1 move 200 300, 1.5 wheel 2, 2 press, 2.1 release, 3 key Space" ./target/release/mps video.mkv
```

| Step | What it does |
| --- | --- |
| `move <x> <y>` | Moves the pointer there, in logical pixels, from the top left corner below the menu bar |
| `press [button]`, `release [button]` | `left` if none is named, or `right`, `middle`, `back`, `forward`, `other`, with modifiers in front: `press Ctrl+back` |
| `leave` | The pointer leaves the window |
| `wheel <down> [right]` | Wheel clicks; negative ones go up and left |
| `shiftwheel <down> [right]` | The same with Shift held |
| `touch <down> [right]` | Scrolls as a touchpad does: `0.3` is less than a click |
| `key <name>` | Presses and releases a key, named as in [`src/window/input/keys.rs`](../src/window/input/keys.rs): `Space`, `Escape`, `S`, `Ctrl+o` |
| `type <text>` | Types a text, without commas |

- After the window has resized itself, a press counts only after a `move`, as with a real pointer.
- Input doesn't reach the menu bar.
