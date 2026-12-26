# UI, Elements, Layers & Composition

Reference for `shell.ui` and `shell.layers`: elements and their properties, events, themes, animations, scrolling, text input, popups, dropped files, layers, slots, and changing other plugins' elements.

Back to [API Reference](../API.md).

---

## Contents

- [Element Constructors & Properties](#element-constructors--properties)
- [Element Events](#element-events)
- [Colors, Themes & System Dark Mode](#colors-themes--system-dark-mode)
- [Animations, Loops, Sizes & `frame` Events](#animations-loops-sizes--frame-events)
- [Scrolling (`scroll`)](#scrolling-scroll)
- [Focus, Keyboard Navigation & Text Input](#focus-keyboard-navigation--text-input)
- [Popups & Modal Dialogs (`shell.ui.popup`)](#popups--modal-dialogs-shelluipopup)
- [Drag and Drop (`drop_*` Events)](#drag-and-drop-drop_-events)
- [Fonts & Global UI Scaling / Motion](#fonts--global-ui-scaling--motion)
- [Pixel Art, Sheets & Skins](#pixel-art-sheets--skins)
- [Render Layers & Subtitle Collision (`shell.layers`, `push_subs`)](#render-layers--subtitle-collision-shelllayers-push_subs)
- [Extending Other Plugins (`slot`, `find`, `style`)](#extending-other-plugins-slot-find-style)

---

## Element Constructors & Properties

Elements are laid out with flexbox (`taffy`) in **interface units**: logical pixels divided by `shell.ui.scale`. Text is shaped with HarfRust, and everything is drawn on the GPU.

```lua
local ui = shell.ui

local layer = shell.layers.add("myplugin", { above = "subs-2" })   -- elements show once they're in a layer

local box   = ui.box{ parent = layer, direction = "row", gap = 8, padding = { 10, 14 }, radius = 12, fill = "panel/80" }
local label = ui.text("0:00 / 0:00", { size = 14, weight = 500, tabular = true })
local icon  = ui.icon("play_arrow", { size = 24, color = "controls" })
local pic   = ui.image("art/poster.jpg", { width = 140, height = 210, fit = "cover", radius = 10 })
local shape = ui.shape("M8 5v14l11-7z", { width = 24, height = 24, view_box = { 0, 0, 24, 24 }, fill = "controls" })
local input = ui.input{ placeholder = "Search", width = 240, size = 15 }
local popup = ui.popup{ at = box, side = "bottom", at_gap = 6, children = { ui.text("Hello") } }

box:add(label)
box:set{ opacity = 0.9, radius = 16 }   -- several properties at once
label.text = "0:01 / 0:00"              -- or one
```

`text`, `icon`, `image`, `shape` and `shader` take their main value first or in the table: `ui.text{ text = "Hello" }`. `ui.shader` has a page of its own: [Shaders](shaders.md).

### Common Methods & Read-Only Properties

| Method | Does |
| --- | --- |
| `el:set{ ... }` | Sets several properties |
| `el:animate(props, transition?, done?)` | Changes properties with a motion of its own, then calls `done`. Without `transition` they change at once. See [animations](#animations-loops-sizes--frame-events) |
| `el:add(child, index?)` | Puts an element in this one, at the end or at `index` (from 1) |
| `el:remove(props?, transition?, done?)` | Removes it and everything in it; with `props` it [leaves](#leaving) first. `el.parent = nil` only takes it out, to be put back later |
| `el:throw(property, speed, opts?, done?)` | Lets it go on with a speed and come to rest. See [letting go](#letting-go-throw) |
| `el:children()` | A list of what's in it |
| `el:rect()` | `{ x, y, width, height }` in the window, in interface units |
| `el:on(event, [button,] fn, opts?)` | Listens to an [event](#element-events); gives a handle with `:remove()` |
| `el:focus(on?)` | Gives it the keyboard's focus, or takes it away with `false`; `true` if it did |
| `el:color(name)` | A color as this element sees it, as `"#rrggbbaa"`; `nil` if no theme has that name |

- **Read-only fields**: `el.id`, `el.kind`, `el.removed`, `el.is_shown`, `el.is_hovered`, `el.is_focused`, `el.shows_focus`, `el.is_pressed`. `is_shown` is true when the element and everything it's in is visible (also after other plugins' styles), in a layer, and in open popups. Faded or scrolled out of sight still counts as shown.
- **Setting back to default**: setting a property to `nil` restores its default (`el.direction = nil`).
- **Conditional `children`**: a `false` in the list is left out: `children = { a, show and b, c }`. A `nil` ends the list, as Lua counts it.
- **Elements as table keys**: two handles to the same element are equal with `==`, but a handle is made anew each time one is given (`ui.find`, `:children()`, events), and a table tells them apart. Key tables by `el.id`: `seen[el.id] = true`.
- An unknown property or event name is an error.

### Property Reference

| Group | Properties |
| --- | --- |
| **Hierarchy & Control** | `parent` (an element or a layer), `children`, `name` (for `ui.find` and `ui.style`; only when it's made), `visible` (`false` also takes it out of the layout), `clip` (cuts what's in it to its rounded shape), `interactive` (`false`: the pointer goes through it and what's in it; `true`: it takes the pointer without handlers), `push_subs`, `theme`, `stagger` (what's in it [comes in one after another](#one-after-another-stagger)) |
| **Flex Layout** | `width`, `height`, `min_width`, `max_width`, `min_height`, `max_height`, `basis` (number, `"50%"` or `"auto"`), `grow` (0), `shrink` (1), `aspect_ratio`, `direction` (`"row"`, `"column"`, `"row_reverse"`, `"column_reverse"`), `align`, `self_align` (`"start"`, `"center"`, `"end"`, `"stretch"`, `"baseline"`), `justify` (`"start"`, `"center"`, `"end"`, `"between"`, `"around"`, `"evenly"`, `"stretch"`), `gap`, `row_gap`, `column_gap`, `padding`, `margin` (`n`, `{ v, h }`, `{ t, r, b, l }` or `{ top =, right =, bottom =, left = }`), `flex_wrap` (`bool`), `border` (width) |
| **Positioning** | `position` (`"relative"` or `"absolute"`), `left`, `right`, `top`, `bottom`, `inset` (all four, written as `padding` is), `over` (another element in the same box: lies over it) |
| **Visuals (animatable)** | `opacity`, `fill` (color or gradient), `border_color`, `color` (of text and icons), `radius` (number or `{ tl, tr, br, bl }`), `offset_x`, `offset_y`, `scale` (number or `{ x =, y = }`), `rotate` (degrees), `shadow`, `drop_shadow`, `blur` (number or `{ x =, y = }`), `underline` |
| **Visuals (not animated)** | `origin` (what `scale` and `rotate` turn about, default `{ 0.5, 0.5 }`), `backdrop_blur` (radius: frosted glass over what's under the box), `fade` (edges that fade out over so many units: a number, or as `padding` is written), `blend` (`"multiply"`, `"screen"`, `"overlay"`, `"darken"`, `"lighten"`, `"color_dodge"`, `"color_burn"`, `"hard_light"`, `"soft_light"`, `"difference"`, `"exclusion"`, `"hue"`, `"saturation"`, `"color"`, `"luminosity"`) |
| **States & Transitions** | `hover`, `focused`, `pressed` (tables of animatable properties, `width` and `height` included; `pressed` goes over `focused`, that over `hover`), `from` (where it starts when it's made), `transition`, `motion` (`"full"`, `"less"` or `"none"` for this one, whatever `shell.ui.motion` is), `fps` (steps its animations at that rate, for a deliberately choppy look) |
| **Pointer & Keyboard** | `cursor` (a CSS cursor name: `"pointer"`, `"grab"`, `"ew-resize"`, `"text"`, ...), `focusable`, `focus_keys`, `cues` ([sounds](sounds.md#other-sounds-for-some-elements-cues)) |
| **Text (`ui.text`)** | `text` (a string, or a list of strings and `{ text =, color =, weight =, size =, family =, opacity =, underline =, strike = }`), `size` (14), `weight` (400), `family`, `line_height` (1.25, times the size), `wrap`, `max_lines`, `ellipsis` (on unless `false`), `glide` (text too long for its box goes along like a ticker: `true`, or `"hover"` while the pointer is on what it's in; it fades out at the end otherwise), `tabular` (digits of one width), `text_align` (`"start"`, `"center"`, `"end"`), `strike`, `underline` (`bool`, or how much of the line is there, `0..1`), `outline = { width =, color = }` |
| **Icon (`ui.icon`)** | `icon` (a ligature name such as `"pause"`), `size` (24), `family` (default `"icons"`), `tight` (as wide as what's drawn, not `size`) |
| **Image (`ui.image`)** | `source` (a file, an `http(s)` address, or a picture from `shell.media`), `data` (a picture file's bytes), `fit` (`"contain"` if left out, `"cover"`, `"fill"`, `"none"`, `"scale_down"`, `"tile"`), `part`, `slice`, `zoom`, `smooth`, `tint` ([Pixel Art](#pixel-art-sheets--skins)), `focus` (which part shows, `{ x, y }` from 0 to 1, default the middle). Read-only: `loaded`, `natural_width`, `natural_height` |
| **Shape (`ui.shape`)** | `path` (SVG path data), `view_box = { x, y, width, height }` (default `{ 0, 0, 24, 24 }`), `stroke = { width =, color =, cap =, join =, dash = }` (`cap`: `"butt"`, `"round"`, `"square"`; `join`: `"miter"`, `"round"`, `"bevel"`; the first if left out) |

- **Images** can be PNG, JPEG, WebP, GIF (the first frame) or BMP. One with a side over 8192 px is scaled down. The same file or address is decoded once while anything shows it. A file outside your plugin's own folders and those of its dependencies asks for `read_files`, an address for `network` ([permissions](permissions.md)).
- **`shape:morph_to(path, transition, done?)`** moves a shape to another path: point by point when both use the same commands in the same order, otherwise with a crossfade.

```lua
pic:on("load", function(e) print(e.natural_width, e.natural_height, e.current) end)   -- current is false for the picture of a source it had before
pic:on("error", function(e) print(e.message) end)
shape:morph_to("M6 5v14l11-7z", { spring = 0.3, bounce = 0.2 })
```

### Gradients & Shadows

```lua
ui.box{
    fill = { linear = 135, stops = { { 0, "accent" }, { 1, "#7b2ff7" } } },   -- degrees: 0 up, 90 right
    shadow = { x = 0, y = 8, blur = 24, spread = 0, color = "#000000aa" },    -- only color is needed; false: none
    hover = { shadow = { y = 12, blur = 32, spread = 2, color = "#000000cc" } },
    transition = { shadow = 0.2 },
}
ui.box{ fill = { radial = { 0.5, 0.5 }, radius = 0.5, stops = { { 0, "#fff" }, { 1, "#fff0" } } } }
ui.box{ fill = { sweep = { 0.5, 0.5 }, start = 0, stops = { { 0, "#f00" }, { 1, "#00f" } } } }
label.drop_shadow = { x = 2, y = 3, blur = 6, color = "#000c" }               -- follows the drawn shape: text, icons, shapes, pictures
```

- Centers are fractions of the box; a radial gradient's `radius` is a fraction of its longer side.
- A gradient doesn't move to another one: it changes at once. Its named colors do glide with the theme.
- `drop_shadow` takes no `spread`.

---

## Element Events

```lua
local row = ui.box{ parent = layer, width = 200, height = 40 }
row:on("click", function(e) print(e.x, e.y, e.button) return true end)       -- the left button
row:on("click", "right", function(e) print("menu") end)                      -- another button, or "any"
row:on("drag", function(e) print(e.dx, e.dy) end)                            -- also past its edges, until let go
local h = row:on("enter", function() end, { priority = 10 })                 -- before handlers of a lower priority (0)
h:remove()
```

| Events | In the event, besides the fields below |
| --- | --- |
| `enter`, `leave`, `move` | |
| `press`, `release`, `click`, `double_click` | `button`; `key` in a `click` made with Enter or Space |
| `drag_start`, `drag`, `drag_end` | `button`, `dx`, `dy` (how far from where it began); `drag_end` also `vx`, `vy` (how fast it was let go, in units a second) |
| `wheel` | `dx`, `dy` |
| `scroll` | See [scrolling](#scrolling-scroll) |
| `focus`, `unfocus`, `key`, `change`, `submit` | See [focus and text input](#focus-keyboard-navigation--text-input) |
| `close` | See [popups](#popups--modal-dialogs-shelluipopup) |
| `drop_enter`, `drop_move`, `drop_leave`, `drop` | See [drag and drop](#drag-and-drop-drop_-events) |
| `load`, `error` | Of an image: `natural_width`, `natural_height`, `current`; `message` |
| `frame` | See [per-frame callbacks](#per-frame-callbacks-frame) |

- Every event has `x`, `y` (the pointer, from the element's top left), `width`, `height`, `element` (the one that's listening) and `target` (the innermost one hit).
- Pointer events go to the innermost element first, then to those it's in, until a handler returns `true`. `enter` and `leave` come to each element by itself.
- Button names: `"left"`, `"right"`, `"middle"`, `"back"`, `"forward"`, `"other"`, `"any"`. Without one, the left.
- Handlers of the same priority all run, in the order they were made. A `true` keeps those of a lower priority from running.
- An element takes the pointer from what's under it when it has a handler for a pointer event, a `cursor`, `hover` or `pressed`, or when it scrolls or is `focusable`. `interactive` overrides that.

---

## Colors, Themes & System Dark Mode

A color is `"#rgb"`, `"#rgba"`, `"#rrggbb"`, `"#rrggbbaa"`, `"transparent"` or a name from the theme (`"accent"`). Each can have a percentage of opacity: `"controls/14"`.

```lua
shell.ui.theme:set{ panel = "#141416", text = "#ffffff", accent = "#f47521" }
shell.ui.theme.accent = "#e50914"
shell.ui.theme:set({ accent = "#e50914" }, 0.3)   -- everything drawn with it glides there together, in 0.3 s

-- other colors for one element and everything in it
local card = ui.box{ fill = "panel", theme = { panel = "#f4f4f6", text = "#1c1c1e" } }
card:animate({ theme = { panel = "#ffffff" } }, 0.25)

-- the desktop's light or dark mode
local function apply_scheme(scheme)
    local dark = scheme ~= "light"
    shell.ui.theme:set({ panel = dark and "#141416" or "#f4f4f6", text = dark and "#ffffff" or "#1c1c1e" }, 0.25)
end
apply_scheme(shell.ui.color_scheme)               -- "dark", "light" or nil; may still be nil in load(), until the desktop has answered
shell.ui:on("color_scheme", apply_scheme)
```

- `shell.ui.theme` is shared by all plugins. Its colors are hex codes only. mps itself sets just `text` (white); every other name comes from a plugin, and a name nothing sets is drawn magenta.
- Without a motion, each element moves to a new theme color with its own `transition`.
- An element's `theme` can also use names from around it (`theme = { panel = "accent" }`). Names it doesn't give stay those around it. Setting it replaces the whole table; `nil` takes it away.
- `transition = { theme = 0.3 }` makes every change of an element's own `theme` glide; `all` doesn't cover it.
- Text without a `color` uses `text`.
- Popups are in a layer, not in what they're beside: give them a `theme` of their own if they need one.
- `el:color("accent/40")` gives the color as `el` sees it, with every `theme` and style around it.

---

## Animations, Loops, Sizes & `frame` Events

### Transitions & Springs

A motion is one of these:

| Motion | Meaning |
| --- | --- |
| `0.2` | Seconds; eases out |
| `{ duration = 0.2, ease = "in_out", delay = 0.1 }` | `ease`: `"linear"`, `"in"`, `"out"` (if left out) or `"in_out"` |
| `{ spring = 0.3, bounce = 0.25, delay = 0.1 }` | A spring that settles in about that time; `bounce` from 0 (none, if left out) to 0.9 |

`transition` takes one motion for everything, or one for each property, with `all` for the rest: `{ all = 0.15, opacity = 0.25 }`. It counts for every later change, those by `hover`, `focused` and `pressed` included. `el:animate(props, motion, done)` uses a motion just once.

```lua
local bar = ui.box{
    parent = layer, width = 200, height = 40, fill = "panel",
    transition = { opacity = 0.25, offset_y = { spring = 0.35 } },
    from = { opacity = 0, offset_y = 12 },        -- comes in from here when it's made
}
bar.opacity = 0.5
bar:animate({ scale = 1.05 }, { spring = 0.3, bounce = 0.5 }, function() print("arrived") end)
```

### Animating Sizes & Insets

```lua
local fold = ui.box{ parent = layer, direction = "column", height = 0, clip = true, transition = { height = 0.3 },
    children = { ui.box{ padding = 12, children = { ui.text("More") } } } }
fold.height = "auto"                              -- opens to the size of what's in it
fold:animate({ height = 0 }, 0.2)
```

- `width` and `height` move like the visuals, also to and from `"auto"`, and what's beside them moves along. Give the box `clip = true`, and put the padding on a box inside it, so it can close completely.
- When only the content of an `"auto"` box changes, the box has its new size at once.
- `left`, `right`, `top` and `bottom` of an absolutely placed box move too, but only by name: `transition = { top = 0.2 }`, or `inset` for all four. `all` leaves them out.
- `el.height` reads what was set; `el:rect()` gives where the element is now.

### Loops

```lua
local dot = ui.box{ parent = layer, width = 8, height = 8, radius = 4, fill = "accent", transition = 0.2 }
local handle = dot:animate(
    { scale = 1.4 },
    { duration = 0.5, ease = "in_out", loop = "alternate", pause = 0.2, times = 3 },
    function() print("finished") end
)
handle:cancel()                                   -- back to its own value, with its transition
```

| Key | Meaning |
| --- | --- |
| `loop` | `true`: starts over each time; `"alternate"`: there and back |
| `pause` | Seconds it rests wherever it arrives (0) |
| `times` | How many rounds; there and back is one. Left out: until it's stopped, and `done` is never called |

- Every animatable visual can loop, but not `width`, `height`, insets, gradients or a shader's `params`.
- The property keeps its own value: `dot.scale` still reads 1. Setting or animating the property ends the loop too.
- A loop that can't be seen isn't drawn.

### Steps

A list of tables goes through them one after another: a shake, a pop, a swing.

```lua
bell:animate({ { rotate = 14 }, { rotate = -10 }, { rotate = 6 }, { rotate = 0 } }, 0.09)
heart:animate({ { scale = 1.3, transition = 0 }, { scale = 1 } }, { spring = 0.35, bounce = 0.4 })
```

- Each step takes the motion given after the list, or a `transition` of its own (`0`: there at once; a `delay` waits before it).
- A step leaves what it doesn't name as it is.
- The last value is the element's own from the start: `bell.rotate` reads 0.
- With `loop = true` the list starts over, and the element keeps its own values, as in any loop. `cancel()` works the same way.
- What can loop can go by steps.

### Leaving

```lua
row:remove({ opacity = 0, offset_x = 24 }, 0.2)
fold:remove({ height = 0 }, 0.2, function() print("gone") end)
```

`el:remove(props, transition?, done?)` animates first and then removes. The element counts as removed from the call on: `el.removed` is true, the pointer goes through it, and it loses the focus. It keeps its room until it's gone.

### One After Another (`stagger`)

```lua
local list = ui.box{ parent = layer, direction = "column", gap = 4, stagger = 0.03 }
for i = 1, 8 do
    list:add(ui.box{ width = 160, height = 24, radius = 6, fill = "text/20", from = { opacity = 0, offset_y = 8 }, transition = 0.2 })
end
```

Each child with a `from` starts that much later than the one before. `stagger = { each = 0.03, most = 0.3 }` limits how long the last ones wait. A child added once the others have started doesn't wait.

### Gliding to a New Place

`transition = { place = 0.25 }` makes an element glide when the layout puts it elsewhere: another order, something added, removed or hidden before it.

```lua
list.stagger = nil
for _, row in list:children() do row.transition = { place = { spring = 0.35 }, opacity = 0.2 } end
list:add(list:children()[8], 1)                   -- the last goes to the top, the others make room
```

`over = el` lays an element over another in the same box, in its place and at its size. With `place` it's a highlight that glides from one to the next:

```lua
local mark = ui.box{ radius = 6, fill = "accent/40", transition = { place = { spring = 0.3 } } }
list:add(mark, 1)                                 -- first: under the others
mark.over = list:children()[3]
```

- Only by name: `all` leaves `place` out.
- It only moves what's drawn. The layout is there at once, and so is the pointer's idea of where things are.
- A box with nothing in it glides to its new size too. For others, use `width` and `height`.
- Nothing glides while the window or the interface changes its size, or while a size beside it is moving.
- If what it lies over is removed, it stays where it was, and `over` reads `nil`.

### Letting Go (`throw`)

```lua
local from
card:on("drag_start", function() from = card:throw("offset_x", 0) end)      -- caught, also on its way
card:on("drag", function(e) card.offset_x = from + e.dx end)
card:on("drag_end", function(e)
    local to = card:throw("offset_x", e.vx, { snap = 240, min = -960, max = 0 })
    print("page", -to / 240 + 1)
end)
```

`el:throw(property, speed, opts?, done?)` lets `offset_x`, `offset_y` or `rotate` go on with a speed (units or degrees a second) and come to rest. It returns where that will be.

| Key | Meaning |
| --- | --- |
| `snap` | Places to stop at, the nearest to where it would have gone: a list, or the distance between them |
| `min`, `max` | It goes no further |
| `spring`, `bounce` | How it goes to such a place (0.45, 0) |

A speed of 0 stops it where it is and returns that.

### Moving Many at Once (`group`)

```lua
local dots, xs, ys = {}, {}, {}
for i = 1, 2000 do dots[i] = ui.box{ parent = layer, position = "absolute", width = 3, height = 3, fill = "text" } end
local swarm = ui.group(dots)
layer.root:on("frame", function(e)
    for i = 1, #dots do
        xs[i] = 400 + 300 * math.cos(e.time + i)
        ys[i] = 300 + 200 * math.sin(e.time * 1.3 + i)
    end
    swarm:set{ offset_x = xs, offset_y = ys }
end)
```

- `group:set(values, transition?)` takes `offset_x`, `offset_y`, `scale`, `scale_x`, `scale_y`, `rotate` and `opacity`, each a list with a number for every element, or a `buffer` of them (`buffer.writef32`).
- Without a transition each element goes by its own. NaN leaves one as it is, and so does an element that was removed.
- Good for sprites, particles and bars that follow the music: moving 5000 elements every frame took 1.8 ms this way, and 5.8 ms one by one.

### Per-Frame Callbacks (`frame`)

```lua
local speed = 100
local h = meter:on("frame", function(e)
    needle.rotate = 40 * math.sin(e.time * 3)     -- e.time: when the picture is drawn, as shell.now() counts
    speed = speed * 0.1 ^ e.dt                    -- e.dt: seconds since the last one
end)
h:remove()
```

It's called once for each picture the window shows, before it's drawn. Prefer it to `shell.on("frame", fn)`: an element's comes only while some of it can be seen, not when it's hidden, faded out or scrolled away. Neither comes while the window isn't shown (minimized, say). As long as anyone listens the whole window is drawn anew for every frame, so use a transition or a loop where one will do.

---

## Scrolling (`scroll`)

```lua
local list = ui.box{
    parent = layer, height = 300, direction = "column",
    scroll = "y",                                 -- "x", "y" or "both"; boxes only
    scroll_drag = true,                           -- can be pulled with the left button, and runs on when let go
    scroll_step = 60,                             -- units per click of the wheel (60 if left out)
    fade = { bottom = 32 },                       -- on a box that scrolls: only while there's more beyond that edge
    transition = { scroll = { spring = 0.3 } },   -- this if left out; 0: at once
    children = rows,
}

list:on("scroll", function(e)                     -- the position, the content or the box changed; also once at the start
    thumb.height = e.height * e.height / e.content_height
    thumb.offset_y = e.scroll_y * e.height / e.content_height
end)
list.scroll_y = 0                                 -- goes there
list:scroll_to(row)                               -- until the row shows; or list:scroll_to(row, "start" | "center" | "end")
```

- The event has `scroll_x`, `scroll_y`, `content_width`, `content_height`, `width` and `height`. It tells where the scrolling is going, once, not every step: a thumb with the same transition moves in step.
- The same names can be read on the box. `scroll_x` and `scroll_y` can be set and animated too.
- The wheel goes to the innermost box that can still scroll. Shift turns it sideways. A `wheel` handler that returns `true` keeps it from scrolling.
- What's out of sight is skipped when drawing, so lists of thousands of rows stay light. Shapes, and the boxes they're in, are the exception: they're always drawn.
- What a box or picture covers isn't drawn either, the video included, while it's opaque, fills the window and doesn't move.
- `position = "absolute"` children scroll along: put a scrollbar beside the box, not in it.

---

## Focus, Keyboard Navigation & Text Input

```lua
local panel = ui.box{ parent = layer, direction = "column", focus_keys = "tab" }   -- "tab", "arrows" or "both"
local search = ui.input{ parent = panel, width = 260, placeholder = "Search", size = 15 }
search:on("change", function(e) filter(e.text) end)
search:on("submit", function(e) run(e.text) end)                                   -- Enter

local item = ui.box{ parent = panel, focusable = true, height = 32, focused = { fill = "accent" } }
item:on("click", function() run("item") end)                                       -- Enter and Space click it too

panel:on("key", function(e)                                                        -- e.key, e.text, e.repeated
    if e.key == "Escape" then close() return true end
end)
search:focus()
```

- **Focus**: one element at a time has it (`shell.ui.focused`). A left click gives it to the innermost `focusable` element; inputs are focusable by themselves. A click elsewhere takes it away. `el:focus()` on a box that isn't focusable goes to the first element in it that is. The events are `focus` and `unfocus`.
- `focused` and `is_focused` also count for everything the focused element is in, so the box around an input can light up.
- **`shell.ui.focus_shows = "keys"`**: only a focus that came by key is seen, so a button that was clicked doesn't stay lit. `"always"` is the default. It decides over `focused` in the whole interface; for looks of your own, read `el.shows_focus` instead of `is_focused`. What's typed into always shows its focus.
- **`focus_keys`** says which keys move the focus inside a box: Tab and Shift+Tab in the tree's order, arrows by where things are on screen. A box with arrows is one stop for Tab.
- **Keys** go to the focused element first, then to those it's in. At each one its `key` handlers come first (return `true` to stop there), then what it does with the key itself. The rest goes on to `shell.keys`, but never keys that type or move in text while an input has the focus.

| Input property | Meaning |
| --- | --- |
| `text` | What's in it. Setting it sends no `change`: that's for what the user does |
| `placeholder` | Shown while it's empty |
| `multiline` | Several lines: Enter starts a new one, Ctrl+Enter is `submit` |
| `password` | Shows dots; can't be copied from, and input methods are told not to remember it |
| `max_length` | The most characters it takes |
| `caret` | How many characters are before the caret |
| `selected`, `:select(from?, to?)` | The selected text (read-only); selects characters as `string.sub` counts them, all if left out |
| `caret_color`, `selection_color`, `placeholder_color` | From the text's color if left out |

`size`, `weight`, `family`, `line_height`, `tabular`, `text_align` and `color` are as for text. An input is 200 units wide unless you give it a `width` or it grows. The usual keys work: words with Ctrl, selecting with Shift, undo and redo, copy, cut and paste, middle-click paste, and input methods (`text-input-unstable-v3`).

---

## Popups & Modal Dialogs (`shell.ui.popup`)

A popup is a box on top of the rest of its layer, shown while `open` is true. It has every property a box has.

```lua
local menu = ui.popup{
    parent = layer,         -- a layer; not needed when `at` is an element
    at = button,            -- an element, "pointer" or { x, y }; nil: the middle of the window
    side = "bottom-start",  -- "bottom" (if left out), "top", "left" or "right", with "-start" (if left out), "-center" or "-end"
    at_gap = 6,             -- space to what it's at (0)
    edge_gap = 8,           -- space to the window's edges (8)
    dismiss = true,         -- what a press outside and Escape do, see below
    modal = false,          -- true: nothing outside gets the pointer, focus or keys, and the menu bar is greyed
    dim = "#00000080",      -- a color over everything below, which the pointer then can't reach
    closed = { offset_y = -6 },                     -- how it looks while closed; always see-through
    transition = { opacity = 0.15, offset_y = 0.15 },
    children = { ui.text("Hello") },
}
menu.open = true
menu:on("close", function(e) print(e.by) end)       -- "outside", "escape", "popup", "anchor"
```

| `dismiss` | A press outside, and Escape |
| --- | --- |
| `true` (if left out) | Close it, and do nothing else |
| `"through"` | Close it, and the press also does what it does there |
| `"escape"` | Only Escape closes it; what's around it can be used meanwhile |
| `false` | Nothing: the plugin closes it |

- `close` comes only when something other than your plugin closed it: a press outside, Escape, the popup it belongs to (`"popup"`), or what it's at was removed or hidden (`"anchor"`).
- If it doesn't fit on its side it goes to the other one when there's more room there (`menu.placed` says which side it's on), then it's moved until it's inside the window. It's never larger than the window: give long ones `scroll = "y"`.
- In the middle of the window (`at = nil`), `left`, `right`, `top` and `bottom` can place it instead.
- A popup at an element in another popup is its submenu: a press in it isn't outside the first, and closing the first closes both.
- A popup goes in a layer, never in an element or a slot. A layer above still covers it.

---

## Drag and Drop (`drop_*` Events)

Elements and the window can take files, addresses and text dragged from other programs:

```lua
panel:on("drop_enter", function(e) panel.border_color = "accent" end)     -- e.type: "files" or "text"
panel:on("drop_move",  function(e) print(e.x, e.y) end)
panel:on("drop_leave", function() panel.border_color = "transparent" end) -- it went away, or was dropped
panel:on("drop", function(e)
    for _, path in e.paths do player.open(path, "append-play") end
    return true
end)

shell.window:on("drop", function(e)                                       -- anywhere; "drop_enter" and "drop_leave" too
    if e.over_ui then return end                                          -- over an element that takes drops
    print(e.paths[1], e.urls[1], e.text)
end)
```

- `e.paths` and `e.urls` are lists (empty if there are none), `e.text` is a string or `nil`. They're only in `drop`: before that nobody knows more than `e.type`. `"files"` can also be addresses.
- `e.x` and `e.y` count from the element's top left in interface units; on the window, in logical pixels.
- The innermost element with a `drop_*` handler gets it, then those it's in, until one returns `true`; then the window. These handlers don't make an element take clicks.
- What was dropped may be read by every plugin without asking until mps closes, a folder with what's in it (but for hidden files). A dropped address may be opened. Writing to a dropped file still asks.

---

## Fonts & Global UI Scaling / Motion

```lua
shell.ui.fonts.add{ family = "Inter", file = "fonts/Inter-Medium.ttf", weight = 500, default = true }
shell.ui.fonts.add{ family = "icons", file = "fonts/material-icons-round.otf" }
local has_mono = shell.ui.fonts.has("JetBrains Mono")   -- whether a plugin has added that family
local w, h = shell.ui.measure("00:00", { size = 14, weight = 600, tabular = true })   -- also family, line_height

shell.ui.scale   = 1.25                           -- the whole interface's size, 0.25 to 8; eases there in 0.28 s
shell.ui.corners = 1.0                            -- times every corner radius: 0 square, 1 as made, up to 4
shell.ui.motion  = "full"                         -- "full", "less" or "none"
shell.ui.focus_shows = "always"                   -- "always", or "keys": a focus given by a click isn't seen
shell.ui:on("resize", function(w, h) end)         -- the size in units changed: the window's, or the scale
```

- **Fonts are shared by all plugins.** Without a `default` font, text is in the system's sans-serif. Installed fonts can't be used by name: a family is only what a plugin added. mps has no icon font of its own: `ui.icon` needs one added as `"icons"`, with ligature names.
- **`scale`, `corners` and `motion` are for the whole interface**, every plugin's. Leave them to the user's choice.
- **`motion`**: `"less"` takes the bounce out of springs, and loops stay at their own value. `"none"`: every change is there at once. An element with a `motion` of its own goes by that one instead: `el.motion = "none"` for one that never moves, or `"full"` for the few that do in an interface that keeps still. `nil`: as everything else.
- **Lay things out with `shell.ui.width` and `shell.ui.height`** (read-only, in units), never with `shell.window.width` and `.height`, which are logical pixels.
- Fully round corners (a radius of at least half the shorter side) stay round whatever `corners` is.

---

## Pixel Art, Sheets & Skins

An image can be one part of a larger picture, and stretch without its edges going along. That's what a game's sheet of buttons, bars and icons needs.

```lua
local ui = shell.ui
local sheet = ui.pictures.add("sheet", "art/sheet.png")     -- shares it with every plugin; gives the source that's it

-- a button: 200x20 of the sheet, at twice its size, its 3 pixels of edge kept whatever its width
local button = ui.box{ width = 180, height = 40, align = "center", justify = "center", children = {
    ui.image{ source = sheet, part = { 0, 66, 200, 20 }, slice = 3, zoom = 2, smooth = false, fit = "fill", position = "absolute", inset = 0 },
    ui.text{ text = "Play", size = 16 },
} }

-- a background of 16x16 tiles
ui.image{ source = "art/tile.png", fit = "tile", zoom = 2, smooth = false, position = "absolute", inset = 0 }

-- pictures in place of icons, in every plugin; nil: the font's again
ui.pictures.icons{
    pause = { source = sheet, part = { 0, 0, 16, 16 }, smooth = false, least = 24 },
    -- several for one icon, each from a size on; with `tint`, in the icon's colour
    play_arrow = { { source = sheet, part = { 16, 0, 16, 16 }, smooth = false, tint = true, least = 24 }, { source = sheet, part = { 32, 0, 8, 8 }, smooth = false, tint = true } },
}

-- a font made of pixels: its sizes are multiples of 8, so its pixels are all of one size
ui.fonts.add{ family = "Pixels", file = "fonts/pixels.ttf", pixels = 8 }
ui.fonts.use{ text = "Pixels", shadow = { x = 2, y = 2 } }  -- for all text that names no family; ui.fonts.use() ends it
```

- **`part`**: `{ x, y, width, height }` in the picture's own pixels. Without it, all of it.
- **`slice`**: how many of its pixels at each edge keep their size while the middle stretches; a number, or `{ top, right, bottom, left }`.
- **`zoom`**: how large one of its pixels is, for `slice` and `fit = "tile"` (1 if left out).
- **`smooth = false`**: hard pixels instead of soft ones.
- **`tint = true`**: its colors times the element's `color`: a picture in white and greys takes on the interface's colors.
- **`ui.pictures.add(name, file)`** gives `"shared:<plugin>/<name>"`. Any plugin can show that, also one that can't read your files.
- **`ui.pictures.icons`** takes `source` (from `pictures.add`), `part`, `slice`, `zoom`, `smooth`, `tint`, `middle` (`{ x, y }` in the part's pixels: the point that goes in the icon's middle, for one with a shadow or room at one side; its own middle if left out) and `least` (the icon size it's for, and larger: below that the font's is drawn, or the next one of a list). Pictures keep their own colors without `tint`. They're drawn as large as the box, to a quarter of the screen's pixels for each of theirs, and at least `zoom` times. Where two plugins do it, the last one counts.
- **`ui.fonts.use{ text =, icons =, shadow = }`** needs families that were added. Like `scale`, it changes the whole interface. `shadow = { x = 2, y = 2, color = "#00000080" }` puts a hard shadow under all text that names no family: so many units to the right and down (1 if left out), in that color (this one). See-through text doesn't show its shadow through its letters. Dark text has none, nor does an element with a `drop_shadow` of its own. It costs next to nothing: no blur, just the letters once more.

---

## Render Layers & Subtitle Collision (`shell.layers`, `push_subs`)

mps's own layers, from bottom to top: `video`, `subs-1` (the first subtitle track), `subs-2` (the second).

```lua
local bg  = shell.layers.add("ambient", { below = "video" })             -- shows in the letterbox bars
local dim = shell.layers.add("dim", { above = "subs-2", stick = true })
local hud = shell.layers.add("hud", { above = "subs-2" })

shell.layers.list()        -- the names, bottom to top
shell.layers.get("hud")    -- { name, owner, root, remove }, or nil; mps's own have no root
shell.layers.remove("hud") -- your own only, with everything in it; so does hud:remove()
```

- Give exactly one of `above` and `below`. Names are letters, digits, `_`, `-` and `.`, and must be new: start them with your plugin's name.
- A layer's root fills the window. Use the layer as `parent`.
- A layer goes directly above (or below) the one it names, so of two put above the same layer, the later one is under the earlier.
- **`stick = true`** keeps it right next to that layer: those put on the same side later go past it.
- **`push_subs = true`** on an element moves subtitle lines that would run into it out of its way while it's visible, picture subtitles (PGS, DVD) too. Lines the subtitle file places itself (`\pos`, `\move`) stay.

---

## Extending Other Plugins (`slot`, `find`, `style`)

For another plugin's parts, write its name and a colon first (`"other:controls"`), and list it in your `plugin.toml` under `[dependencies]`, with `order = "after"` so it's loaded before you.

### Slots (`shell.ui.slot`)

```lua
-- the plugin "other" makes a slot of one of its boxes
ui.slot("controls.right", right_row)

-- yours puts an element in it
ui.slot("other:controls.right"):add(my_button, { order = 150 })
```

- `order` is needed: lower numbers come first. What the owner put in the box directly comes before everything with a number.
- What you put in stays yours: its handlers run in your plugin, and it goes when your plugin stops. `el:remove()` or `el.parent = nil` takes it out.
- When the owner removes the box, what others put in waits, undrawn, until it makes the slot again with a new one.
- `ui.slot(name)` is an error if there's no such slot. `ui.slots()` lists the names of all that have a box.

### Finding & Restyling (`shell.ui.find`, `shell.ui.style`)

```lua
-- another click for another plugin's button
ui.find("other:controls.play", function(btn)
    btn:on("click", function()
        print("mine")
        return true                               -- its own handler doesn't run
    end, { priority = 10 })
end)

-- other looks, whatever the plugin itself sets
ui.style("other:controls", {
    radius = 28,
    opacity = function(own) return own * 0.9 end, -- from what would be there without the style
}, { priority = 5 })
ui.style("other:controls", nil)                   -- takes your style away
```

- `ui.find(name)` gives the first element with that name, or `nil`. With a function, it's called for each there is and each made later; it gives a handle with `:remove()`.
- `ui.style` sets looks, sizes and places, `transition`, `visible`, `cursor`, `cues`, `icon` and the like, not what an element shows or does (`text`, `source`). It gives how many elements have the name now. Calling it again replaces your style for that name.
- The plugin doesn't notice a style: its own values are kept, and come back when the style goes.
- Where two plugins style the same property, the higher `priority` counts (0 if left out), then the plugin loaded last.
- Hide another plugin's element (`{ visible = false }`) rather than removing it: its owner gets errors when it next uses it.
- `el.name` of another plugin's element is `"other:controls.play"`, as `find` and `style` take it.
- Rely on names only: what has none can change in the next version.
