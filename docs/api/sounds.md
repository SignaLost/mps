# Sounds

Reference for `shell.sounds`: short sounds over whatever plays, which event has which sound, and music with transitions between tracks.

Back to [API Reference](../API.md).

---

## Events & Their Sounds

mps comes without sounds. A plugin loads some and says what each is for:

```lua
local sounds = shell.sounds

local tick  = sounds.add("sounds/tick.ogg")
local tock  = sounds.add("sounds/tock.ogg")
local chime = sounds.add("sounds/chime.ogg")

sounds.set{
    click   = tick,
    hover   = { tick, volume = 0.3, pitch = 1.5 },
    type    = { tick, tock },                      -- any of them, never the same twice in a row
    open    = tock,
    finish  = chime,
    ["other:saved"] = chime,                       -- an event of the plugin "other"
}
```

This counts for the whole interface, whichever plugin made it: no button has to know about sounds. If several plugins have a sound for an event, the one that loaded last counts.

### Events of the Interface

| Event | When |
| --- | --- |
| `press`, `release` | A mouse button goes down on something that can be clicked or dragged, and up again |
| `click`, `double_click` | It was clicked. Enter and Space on what has the focus are a `press` and a `click` |
| `hover` | The pointer moves onto something that can be clicked or dragged |
| `focus` | The focus moves by Tab or an arrow key, also when a `key` handler moves it |
| `type` | The user changes the text of an input |
| `scroll` | The wheel or a touchpad moves a box |
| `drag_start`, `drag_end` | Something with drag handlers is held, and let go |
| `drop` | Files or text are dropped on the window |
| `open`, `close` | A popup opens or closes. Not one with `dismiss = false` that isn't modal, such as a tooltip |

### Events of the Window & Playback

| Event | When |
| --- | --- |
| `ready` | The window is there |
| `fullscreen`, `windowed` | It goes to fullscreen, or back |
| `start`, `finish`, `fail` | A file starts, plays to its end, or can't be played |
| `play`, `pause` | Playback goes on or pauses |
| `seek` | Playback jumps |
| `chapter` | Another chapter plays, by itself or after a jump |
| `volume`, `mute`, `unmute` | mpv's volume changes, or it's muted |

The same event has no second sound within 50 ms.

### Events of a Plugin

A plugin tells of its own events by name. They sound once some plugin has a sound for them, and do nothing until then:

```lua
shell.sounds.cue("saved")                    -- others know it as "myplugin:saved"
shell.sounds.cue("saved", { pitch = 1.2 })   -- this time higher
```

Say in the plugin's documentation which events there are. `cue` also takes the names above, for what looks like a click but isn't one to mps: `cue("click")`.

---

## Other Sounds for Some Elements (`cues`)

`cues` on an element changes what happens to it, and to what's in it, into other events:

```lua
local tabs   = shell.ui.box{ cues = { click = "tab", hover = false } }   -- "myplugin:tab", and no sound for hovering
local canvas = shell.ui.box{ cues = false }                              -- none at all
```

- An event nobody has a sound for falls back to the usual one: with no sound for `myplugin:tab`, that's `click`.
- The innermost element that says something about an event counts.
- [`ui.style`](ui.md#finding--restyling-shelluifind-shelluistyle) can set it on another plugin's elements. Write your own events in full there: `cues = { click = "myplugin:heavy" }`.

---

## Playing One Directly

```lua
local chime = shell.sounds.add("sounds/chime.ogg")

chime:play()
chime:play{ volume = 0.5, pitch = 2 }        -- an octave higher, and half as long
```

---

## Music & Other Long Sounds

`long = true` is for what's longer than 30 seconds, or has to fade, repeat or follow something. It's read from its file as it plays:

```lua
local calm   = shell.sounds.add("music/calm.ogg", { long = true })
local battle = shell.sounds.add("music/battle.ogg", { long = true })

calm:play{ loop = true, fade = 2 }           -- from silence, in two seconds
calm:play{ loop = true, volume = 0.4, fade = 1 }     -- while it plays: quieter, in a second
calm:stop(1.5)                               -- fades out
```

One plays once at a time: `play` on one that plays goes on with it, as loud as it says now.

### From One Track to Another

`replaces` names the one that goes. Both are mixed together, so they fit to the sample:

```lua
battle:play{ replaces = calm, fade = 3 }                 -- over each other, for 3 seconds
battle:play{ replaces = calm, when = "end" }             -- right where the other ends, without a gap
battle:play{ replaces = calm, when = "end", fade = 5 }   -- over its last 5 seconds
battle:play{ replaces = calm, bar = 2 }                  -- on its next bar, if one takes 2 seconds (120 beats a minute, 4 to the bar)
battle:play{ replaces = calm, at = "same", fade = 1 }    -- goes on where the other is: two arrangements of one piece
```

- A track that repeats plays its round to the end for one that waits for it with `when = "end"`.
- They can be lined up, each behind the one before:

```lua
one:play()
two:play{ replaces = one, when = "end", fade = 4 }
three:play{ replaces = two, when = "end", fade = 4 }
```

- A track can follow itself: `song:play{ replaces = song, when = "end", fade = 4 }`.
- Two that cross stay as loud as one. With `at = "same"` they're taken for the same music, and added up as they are.
- If the other one is gone by then, or on its way out, it starts at once.

---

## API Summary

| Call | Does |
| --- | --- |
| `sounds.add(file, opts?)` | Loads a sound: any format FFmpeg reads, 30 seconds at most. With `long = true` it's of any length (see above), but not for events. An error if it can't. Files of the plugin's own are free, others ask for [`read_files`](permissions.md) |
| `sounds.set{ event = sound }` | Which events have which sounds. A sound, a table with one or more and `volume` and `pitch`, or `false` for none. Replaces what this plugin set before; `nil` takes all of it away |
| `sounds.cue(name, opts?)` | An event happened. `opts`: `volume`, `pitch` |
| `sounds.volume` | How loud all short sounds of all plugins are, 0 to 1. mps doesn't remember it |
| `sounds.music_volume` | The same for the long ones. At 0 they stand still |
| `sound:play(opts?)` | Plays it, also over itself. `opts`: `volume` (0 to 1), `pitch` (0.25 to 4) |
| `sound:stop(fade?)` | Ends it, wherever it plays. `fade`: seconds, for a long one |
| `sound:duration()` | In seconds. `nil` if a long one's file doesn't say |
| `sound:position()` | Where a long one is, in seconds. `nil` while it doesn't play |

What `play` takes for a long one, besides `volume` and `pitch` (which counts when it starts):

| Option | Meaning |
| --- | --- |
| `fade` | Seconds until it's as loud as that, and the replaced one is gone (0) |
| `loop` | `true`: from the start again at the end |
| `at` | Where it starts: seconds, or `"same"` for where the replaced one is |
| `replaces` | The long sound whose place it takes |
| `when` | `"end"`: so that both are through with the `fade` at the other's end. Left out: now |
| `bar` | Starts at the other's next multiple of so many seconds, counted from its start |
| `done` | A function, called when it has played to its end. Not when it was stopped or replaced before |

- Sounds are apart from the video's: its volume, mute and timing don't change them, nor they it. They come out of the same device (mpv's `audio-device`).
- `volume` goes by ear, like mpv's: 0.5 is about half as loud.
- Up to 32 short ones play at once; with more, the oldest ends.
- They need PipeWire or PulseAudio. Without either there's silence, and a line in the log.
