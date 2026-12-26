# Permissions & Trust Model

A plugin can't read the user's files, use the network, open other apps, run programs, or use the unsafe parts of mpv unless:

1. Its `plugin.toml` **says it needs that**, under `[permissions]`.
2. The **user says Yes** in a prompt, now or earlier with **Remember** (kept in `~/.config/mps/trust.toml`).

Back to [API Reference](../API.md).

---

## Permission Keys (`[permissions]`)

```toml
[permissions]
read_files = true
network    = ["api.example.com", "*.example.org"]
```

Each key is `true`; leave out what isn't needed. `programs` can be a list instead, by name or full path: `programs = ["ffprobe"]`. `network` can be a list of sites instead: `"example.com"` is only that one, `"*.example.com"` is everything under it, but not itself. Devices on the user's network need `network = true`. An unknown key or another value keeps the plugin from loading.

| Key in `plugin.toml` | What asks for it | Answers are per |
| --- | --- | --- |
| `network` | `shell.http.request`, and pictures from an address | Site or device |
| `streams` | Opening an address in mpv (`player.open`, `player.add_track`). mpv follows redirects and playlists by itself, so this is for any address | – |
| `read_files` | Reading files elsewhere than [where it's free](#whats-free): `shell.fs`, `shell.media`, pictures, fonts, shaders, `player.open`, `player.add_track` | Folder |
| `write_files` | Writing, moving, or deleting files elsewhere: `shell.fs`, `to` of `shell.http.request`, `save` of a `shell.media` picture, `player.screenshot` with a path | Folder |
| `open_apps` | `shell.open`: links, files, and folders in other apps | Site, folder, or kind of link |
| `programs` | `shell.run`, and `shell.open` on a program or script | Program |
| `mpv` | `player.command`, `player.command_async`, `player.set` for properties that aren't plainly safe, and mpv's special sources (`av://`, `edl://`, ...) in `player.open` | – |
| `clipboard` | `shell.clipboard`, and reading or observing mpv's `clipboard` property | – |
| `settings` | Changing another plugin's settings, or pressing their buttons. Secrets stay closed | – |
| `permissions` | Seeing other plugins' answers, taking answers back, and having a folder picked for another plugin | – |

A plugin with `mpv` or `programs` can get around all the others: mpv can run programs and write files.

### What's Free

These never ask:

- The plugin's own `shell.paths.data` and `shell.paths.cache` folders, and `shell.db`.
- Reading its own install folder, and those of the plugins in its `[dependencies]`.
- Reading what the user picked in a `shell.dialog.open` of the plugin, and reading and writing what they picked in `shell.dialog.save`, until mps closes. Not where plugins may never write (below).
- Reading what the user dropped on the window, for every plugin, until mps closes.
- Reading the file that's playing with `shell.media`, and opening again what the user opened themselves.
- Reading other plugins' settings, except secrets.

---

## How Prompts & Scoping Work

When a plugin does something that needs a permission:

1. If `plugin.toml` **doesn't have it**, the call is refused without asking, whatever `trust.toml` says. The log has a line about it.
2. If there's an answer already, that counts. The closest one wins: a folder's own answer over that of the folder it's in, and any of them over the answer for everything.
3. Otherwise a desktop dialog asks. The call waits for the answer, no plugin runs meanwhile, playback pauses, and clicks and keys on the player are dropped.

The prompt has a **Remember** checkbox and these buttons:

| Asked for | First button | Second button | |
| --- | --- | --- | --- |
| A website | **This Site**: that exact host | **Any Website** | **No** |
| A device on the user's network, or this computer | **Yes**: that device | – | **No** |
| Files | **This Folder**: the file's folder and everything in it. **This File** where the folder holds too much | **Any Folder** | **No** |
| Another app | **This Site**, **This Folder**, **This File**, or **These Links** (all of a kind, such as `mailto:`) | **Anything** | **No** |
| A program | **This Program**, whatever it's given | **Any Program** | **No** |
| Everything else | **Yes**: the whole kind | – | **No** |

- When one prompt asks for several (`shell.permissions.ask`), it lists them, and the first button is **These Sites** or **These Folders**.
- If no dialog can be shown, the request is refused.
- Without Remember, an answer holds until mps closes. With it, it's kept in `trust.toml`, which plugins can neither read nor write.
- After No, the call gets an error, and the same thing is refused without asking. After three times No to one kind, everything undecided of that kind is refused until mps closes.
- A call that's refused gives its usual error: `nil` or `false` and why, or a Lua error where the call has no such result (`S.set`, `player.observe`, `shell.permissions.list`).

```toml
# ~/.config/mps/trust.toml
[plugins.myplugin]
streams = "denied"

[plugins.myplugin.network]
"api.example.com" = "trusted"
"localhost" = "trusted"               # a device: its address, or "localhost" for this computer

[plugins.myplugin.read_files]
"*" = "trusted"                       # Any Folder
"/home/me/Videos/Private/" = "denied" # with a "/" at the end: everything in it
```

### Built-in Limits

- **Devices on the network**: Any Website never covers this computer or devices on the user's network (`127.0.0.1`, `192.168.*`, `10.*`, ...). Each is asked about by itself, also when a website's name leads to one.
- **Hidden files and folders**: A Yes for a folder, or for Any Folder, doesn't cover what's hidden in it (`.config`, `.git`, `.env`). Each is asked about by itself.
- **Folders that hold too much**: `/`, the home folder and what holds it, `/tmp`, `~/.config`, `~/.cache`, `~/.local`, and the like can't be allowed as a whole. This Folder then covers only the list of what's in it. They can't be moved or deleted either.
- **Closed for every plugin**: the system's folders (`/etc`, `/usr`, `/var`, ...), and places with keys, passwords, logins, and browser profiles (`~/.ssh`, `~/.gnupg`, `~/.mozilla`, ...), unless the user picked just that to read. Always closed are other plugins' data and cache folders, and `trust.toml`.
- **Never written**: mps's config folder and the plugins in it, everything hidden right in the home folder (`~/.bashrc`, `~/.config`, `~/.local`), the XDG folders where they're elsewhere, and `~/bin`. The plugin's own data and cache folders are the exception.
- **Programs the plugin could write itself**, such as a script in its data folder, are never asked about by name: running one takes a Yes for any program.
- **Links** are followed first: where a path really leads decides.
- **Redirects**: Each site on the way needs its own permission, asked before mps connects. Headers such as `Authorization` and `Cookie` don't go along to another server.
- **Whose permission counts**: always that of the plugin that makes the call, also when it sets `source` on another plugin's element.

---

## Inspecting & Managing Permissions (`shell.permissions`)

```lua
-- would it be allowed? Never prompts
local site = shell.permissions.allowed("network", "api.example.com")
local can_write = shell.permissions.allowed("write_files", "~/Videos/notes.txt")
if site == true then
    -- fetch something that's only nice to have, without bothering anyone
end

-- one prompt for several sites or folders, before a longer piece of work
if shell.permissions.ask("network", { "api.example.com", "images.example.com" }) then
    -- all of them are allowed
end

-- the user picks a folder for this plugin in the desktop's dialog
shell.permissions.add(plugin.name, "read_files", function(folder, err)
    if folder then print("can read", folder) end
end)
```

### Functions

| Function | Description |
| --- | --- |
| `shell.permissions.allowed(kind, target?)` | `true` (allowed), `false` (refused, not in `plugin.toml`, or never allowed), or `nil` (it would ask). Never prompts |
| `shell.permissions.ask(kind, targets)` | Asks for all targets that aren't decided yet, in one prompt. For `"network"`, `"*.example.com"` is every site under `example.com`, but not itself: useful when a site sends downloads to servers whose names vary. Returns `true` if all are allowed now |
| `shell.permissions.add(plugin_name, kind, fn)` | Opens the desktop's folder dialog. The folder the user picks is their Yes for it, remembered |
| `shell.permissions.list(plugin_name?)` | The answers there are, one plugin's or everyone's |
| `shell.permissions.forget(plugin_name, kind, target?)` | Takes one answer back, so it's asked again. Returns `false` if there's none |

- **`allowed`**: `target` is a path for `read_files` and `write_files` (required), a host or an address for `network`, a link or a path for `open_apps`, a program for `programs`. The other kinds have none. Without one, `network`, `open_apps`, and `programs` are about any site, anything, or any program.
- **`ask`** is for `network`, `read_files`, and `write_files`, with one target or a list of up to 12. A device on the user's network gets a prompt of its own. The other kinds ask when they're used.
- **`add`** is for `read_files` and `write_files`, and the plugin it's for must have that in its `[permissions]`. The function gets the folder's path, `false` if the user closed the dialog, or `false, err` if there's no dialog to be had or the folder can't be given.
- **`list`** gives tables with `plugin`, `kind`, `target` (`"*"` is any), `allowed`, and `remembered`.
- **`forget`** takes `target` as `list` gives it; left out, it's the answer for any. A No inside a wider Yes can't be taken back before the wider one, as that would allow it: that's an error.

A plugin's own `list` and `add` need no permission. For other plugins they ask for `permissions`, and `forget` always does.
