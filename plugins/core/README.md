# core (Starter Plugin)

The small starter plugin that comes with **mps**, so there's a usable player from the start. It's also a readable example of how a plugin works.

> [!NOTE]
> `core` is **optional and completely replaceable**. `packaging/install.sh` copies it to `~/.config/mps/plugins/core` only if there's no plugins folder yet. Turn it off by renaming that folder to `.core`.

How to extend it (slots, messages on the `"core"` channel, exported modules, element names, actions, settings) is in [docs/CORE_PLUGIN.md](../../docs/CORE_PLUGIN.md).

## File Map

| File | Role |
| --- | --- |
| `plugin.toml` | Manifest: name, version, exported modules, the one permission it needs (`open_apps`, for Show in Folder) |
| `main.lua` | Entry point: starts the rest, in order; the icon font and the colours |
| `options.lua` | The settings |
| **`input/`** | |
| `keys.lua` | The keys, and what they do |
| `pointer.lua` | Clicks and the wheel on the video |
| `drops.lua` | Files, folders and addresses dropped on the window |
| **`window/`** | |
| `init.lua` | The title, and opening maximized or in fullscreen as it was closed |
| `fit.lua` | A size that fits the video |
| `awake.lua` | Keeping the screen on while a video plays |
| **`playback/`** | |
| `speed.lua` | The speeds, and the one mps starts with |
| `playlist.lua` | What a folder plays, shuffling, the end of the playlist |
| `now_playing.lua` | What plays, for the desktop's media controls (`shell.now_playing`) |
| **`menu/`** | |
| `init.lua` | The menu bar |
| `lists.lua` | Lists for menus: tracks, chapters, speeds (exported as `menu`) |
| `open.lua` | The dialogs that open files |
| **`ui/`** | |
| `bar.lua` | The control bar and when it shows, its slots, the seek and volume sliders, the lists of tracks |
| `idle.lua` | The screen while nothing plays, with Open and Open Folder |
| `pause.lua` | The dimmed picture and the pause sign |
| **`shared/`** | Exported, for any plugin |
| `now.lua` | mpv's properties as last told, without waiting for mpv |
| `claims.lua` | Messages that count until they're taken back, such as `hold` and `pause_cover` |
| `seek_drag.lua` | Seeking by dragging along a bar |
| `times.lua` | Times as text: `1:23`, `1:59.052`, `12 min left` |
| `steps.lua` | Long work a little at a time, so nothing waits for it |
| `kinds.lua` | Whether a file is video or audio, by its extension |
| `resources/fonts/` | The icon font, with its licence |
