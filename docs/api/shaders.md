# Shaders (WGSL & GLSL)

Plugins can bring two kinds of shader: **interface shaders** in WGSL, each an element (`shell.ui.shader`), and **video shaders** in mpv's GLSL (`player.shaders`). They run on the graphics card and can't reach files or the network, so both are free. Reading a shader file from outside the plugin's own folders and those of the plugins it depends on asks for [`read_files`](permissions.md).

Back to [API Reference](../API.md).

---

## Interface Shaders (`shell.ui.shader`)

The plugin writes one function, `fn shade(p: vec2f) -> vec4f`. `p` is a point in the element's box (padding and border included), in interface units from its top left corner. The result is a color with **straight alpha**: `vec4f(r, g, b, a)`, each from 0 to 1. mps adds its own declarations after the plugin's code, so the lines in error messages are the plugin's.

### Example Shader + Lua Element

`waves.wgsl`:

```wgsl
struct Params {
    speed: f32,
    tint:  vec4f,    // vec3f and vec4f also take colors from Lua
    rings: i32,
}

fn shade(p: vec2f) -> vec4f {
    let uv   = p / mps.size;
    let glow = exp(-distance(p, mps.pointer) / 40.0);
    let w    = 0.5 + 0.5 * sin(uv.x * f32(params.rings) * 6.2831853 + mps.time * params.speed);
    let pic  = textureSample(input0, mps_sampler, uv);
    return vec4f(mix(pic.rgb, params.tint.rgb, 0.6 * w) + vec3f(glow), 1.0);
}
```

`main.lua`:

```lua
local waves = shell.ui.shader("waves.wgsl", {
    width = 360, height = 200, radius = 20,
    params = { speed = 2, tint = "#3060ff", rings = 3 },
    inputs = { "picture.png" },
})

-- Params move smoothly, whole numbers in whole steps
waves:animate({ params = { speed = 6, tint = "accent" } }, 1.0)

-- The code can be in Lua too
local solid = shell.ui.shader{
    width = 100, height = 100, running = false,
    code = "fn shade(p: vec2f) -> vec4f { return vec4f(p / mps.size, 0.5, 1.0); }",
}
```

A shader has the size, radius, opacity, shadow, transforms, events and children of any other [element](ui.md). Its children are drawn over it.

### Element Properties

| Property | Type / Behavior |
| --- | --- |
| `source` / `code` | A `.wgsl` file (a relative path is in the plugin's folder), or the WGSL as a string, at most 1 MiB. Checked when it's set: a mistake is a Lua error with the message and line. A new shader starts without `params` |
| `params` | Members of the shader's `struct Params` by name: a number, a list of numbers for a vector (`{ 0.5, 1 }`), or a color for a `vec3f` or `vec4f`. Members can be `f32`, `i32`, `u32` and vectors of them. What you set is added to what's there; members never set are 0. They move with `transition = { params = 0.3 }` and `:animate()` |
| `inputs` | Up to 4 pictures (`input0` to `input3`): files, addresses, or pictures from `shell.media`, by the rules of images. Each sends `"load"` (`e.input` from 1 to 4, `e.natural_width`, `e.natural_height`) or `"error"` (`e.input`, `e.message`) |
| `running` | `true` (default): `mps.time` goes on, and a shader that reads it (or `layers`) is drawn at every refresh of the screen. `false`: it stands still |
| `backdrop` | `true`: the shader can read what's drawn under the element, as `backdrop`. `{ reach = 40 }`: it reads at most 40 units outside its box, so only that part of the window is drawn for it. `{ sharp = false }`: `backdrop` is half the window's size, for shaders that blur it anyway. `{ soft = 12 }`: mps blurs it as well, by a Gaussian of that deviation in units, as `backdrop_soft`. All three make it much cheaper on a small graphics chip |
| `filter` | `true`: the element's own box and children are drawn into `content`, and only the shader's result shows. Opacity, shadow, blur and transforms then apply to that result |
| `layers` | Up to 4 names of [layers](ui.md#render-layers--subtitle-collision-shelllayers-push_subs), as `layer0` to `layer3`: `"video"`, `"subs-1"`, `"subs-2"` or a plugin's. A layer has to exist before it's named here |
| `loop_budget` | How many times loops may go round for each pixel, all loops together (default `4096`) |
| `stopped` | Read only: why mps turned the shader off, or `nil` |

> [!TIP]
> Leave `running` on only for shaders that move by themselves. With `running = false`, a shader still follows what it reads.

### When a Shader Is Drawn

Only when something its code reads has changed. What it doesn't name costs nothing: without `mps.pointer` in it, it isn't drawn again as the pointer moves; with it, it follows the pointer, whether it's `running` or not. The same goes for `mps.time`, `mps.scale`, `mps.radius`, `mps_screen_uv`, the pictures, the layers, `backdrop`, and each member of its own `Params`. `backdrop` counts as changed when something moved or changed behind the element, and with every frame of a video there.

### What the Shader Can Read

| Name | Description |
| --- | --- |
| `mps.size` | The element's size, in units (`vec2f`) |
| `mps.radius` | Its corner radii as they're drawn, `shell.ui.corners` included (`vec4f`: top left, top right, bottom right, bottom left) |
| `mps.pointer` | The pointer, in units from the element's top left corner (`vec2f`); far away when it's outside the window |
| `mps.time` | Seconds it has been running (`f32`) |
| `mps.scale` | Device pixels per unit (`f32`) |
| `mps.texel` | The size of one of the shader's pixels, in units (`vec2f`), for smooth edges |
| `mps.budget` | The loop budget (`u32`) |
| `params` | The plugin's `Params`, if it has them. At most 4096 bytes |
| `input0` .. `input3` | The pictures in `inputs`, with smaller sizes (levels `1`, `2`, ... each half the one before and a little softer), which make a wide blur cheap. See-through while there's none |
| `backdrop` | With `backdrop = true`: what's under the element, as large as the window (half of it with `sharp = false`), in 6 sizes (levels `0` to `5`), each half the one before and a little softer |
| `backdrop_soft` | With `backdrop = { soft = 12 }`: the backdrop, blurred that much. One sample is enough, at level `0` |
| `mps.soft` | How much that is, in units (`f32`); 0 while there's none |
| `content` | With `filter = true`: the element's box and children, as large as the element |
| `layer0` .. `layer3` | The layers in `layers`, each as large as the window. See-through where nothing is drawn, as with hidden subtitles |
| `mps_screen_uv(p)` | Where a point of the element is in the window, from 0 to 1: for `backdrop` and layers |
| `mps_sampler` | Reads textures smoothly, and repeats the edge outside them. It doesn't blend between two levels: mix two yourself if a blur has to change smoothly |

- **Textures are premultiplied**, the shader's result isn't. To hand on a pixel that can be see-through, divide its `rgb` by its `a` first.
- **Resolution**: a shader is drawn as large as it's shown, at most 4096 pixels a side; a larger element shows it enlarged.
- **A layer that holds the shader itself** (or another shader) shows that shader as it was a frame ago.

> [!TIP]
> Always give `reach` if you know it. Without it, everything under the element is drawn a second time, for the whole window. Past `reach`, what `backdrop` holds is undefined.

```lua
ui.shader{ source = "lens.wgsl", backdrop = { reach = 24 } }                 -- bends what's at most 24 units away
ui.shader{ source = "frost.wgsl", backdrop = { reach = 60, sharp = false } }  -- a wide blur of its own
ui.shader{ source = "tint.wgsl", backdrop = { reach = 24, sharp = false, soft = 8 } }  -- one that mps makes, once for all that want the same
```

```wgsl
let under = textureSampleLevel(backdrop, mps_sampler, mps_screen_uv(p), 0.0);  // sharp
let soft  = textureSampleLevel(backdrop, mps_sampler, mps_screen_uv(p), 3.0);  // an eighth of the size
let blur  = textureSampleLevel(backdrop_soft, mps_sampler, mps_screen_uv(p), 0.0);
let line  = textureSampleLevel(layer0, mps_sampler, mps_screen_uv(p), 0.0);
let own   = textureSampleLevel(content, mps_sampler, p / mps.size, 0.0);
```

### Example: Reading What's Around

```lua
-- Tinted glass over everything under it
local glass = shell.ui.shader{
    width = 300, height = 120, radius = 16, backdrop = true, running = false,
    code = [[
fn shade(p: vec2f) -> vec4f {
    let soft = textureSampleLevel(backdrop, mps_sampler, mps_screen_uv(p), 3.0);
    return vec4f(mix(soft.rgb, vec3f(0.1, 0.2, 0.4), 0.3), 1.0);
}
]],
}

-- A wave through its own children
local ripple = shell.ui.shader{
    padding = 20, filter = true,
    code = [[
fn shade(p: vec2f) -> vec4f {
    let at = p + vec2f(0.0, 3.0 * sin(p.x / 12.0 + mps.time * 4.0));
    let c = textureSampleLevel(content, mps_sampler, at / mps.size, 0.0);
    return vec4f(c.rgb / max(c.a, 0.001), c.a);
}
]],
    children = { shell.ui.text("Under water", { size = 40 }) },
}

-- A glow behind the subtitles
local shade = shell.layers.add("glow", { below = "subs-1" })
shell.ui.shader{
    parent = shade, position = "absolute", inset = 0, layers = { "subs-1" }, running = false,
    code = [[
fn shade(p: vec2f) -> vec4f {
    var a = 0.0;
    for (var i = 0; i < 16; i++) {
        let t = f32(i) * 0.3927;
        a += textureSampleLevel(layer0, mps_sampler, mps_screen_uv(p + vec2f(cos(t), sin(t)) * 8.0), 0.0).a / 16.0;
    }
    return vec4f(1.0, 0.5, 0.1, a);
}
]],
}
```

> [!WARNING]
> **Reserved names**: a shader can't use these for its own things: `mps`, `MpsInfo`, `mps_sampler`, `input0`..`input3`, `layer0`..`layer3`, `backdrop`, `backdrop_soft`, `content`, `mps_screen_uv`, `params`, `mps_vertex`, `mps_fragment`, `mps_loops`.

### Glass Beside & Over Glass

An element with `backdrop = true` or `backdrop_blur` is a pane. `backdrop` holds everything under it: the video, the layers below, and the interface drawn before it. What it leaves out are panes at the same depth, and what's drawn on those. So glass buttons in a row on a panel each show the panel, not each other.

Panes at one depth that come one after another share one picture of what's under them: a row of buttons costs one drawing pass, not one for each. A pane that lies on another shows it, and needs a pass of its own. `filter` costs a pass for each element, and a layer one, however many shaders read it.

### What Keeps the Graphics Card Safe

1. **Loops**: mps counts every round of every loop. Once a pixel has used up `loop_budget`, all its loops end.
2. **Pieces**: a shader that hasn't been timed yet, or takes over 2 ms, is drawn in pieces of 512 pixels, so the desktop gets the card in between.
3. **Time**: mps measures how long each shader takes on the card.
   - Over `6 ms` in 3 frames in a row: it's drawn at half the resolution, then at a quarter, then turned off.
   - Over `50 ms` in 2 frames in a row, or `500 ms` in one: turned off at once.

A shader that's turned off draws nothing. It gets an `"error"` event with `e.stopped = true` and `e.message`, and `el.stopped` has the reason. Setting its `source` or `code` again starts it again. On a card that can't measure time, slow shaders aren't caught; the log says so.

```lua
waves:on("error", function(e)
    if e.stopped then waves.visible = false else print(e.input, e.message) end
end)
```

A shader that passes the check but that the graphics card's driver refuses draws nothing, with a line in the log.

---

## Video Shaders (`player.shaders`)

mpv's own GLSL user shaders (`//!HOOK`, `//!PARAM`, `//!TEXTURE`; see `glsl-shaders` in [mpv's manual](https://mpv.io/manual/stable/)). Each plugin has a list of its own:

```lua
local ok, err = player.shaders.set{
    { source = "shaders/sharpen.glsl", params = { STRENGTH = 0.6 } },
    { source = "shaders/grain.glsl" },
}

player.shaders.params("shaders/sharpen.glsl", { STRENGTH = 0.8 }) -- false: the shader's own default again
local active = player.shaders.get() -- this plugin's list: { { source =, params = }, ... }
player.shaders.set{}                -- none
```

`shaders/sharpen.glsl`:

```glsl
//!PARAM STRENGTH
//!DESC How much
//!TYPE float
//!MINIMUM 0
//!MAXIMUM 1
0.5

//!HOOK MAIN
//!BIND HOOKED
//!DESC sharpen
vec4 hook() {
    vec4 c = HOOKED_texOff(vec2(0));
    vec4 n = HOOKED_texOff(vec2(1, 0)) + HOOKED_texOff(vec2(-1, 0)) + HOOKED_texOff(vec2(0, 1)) + HOOKED_texOff(vec2(0, -1));
    return c + STRENGTH * (c - n / 4.0);
}
```

- **`set`** replaces the plugin's whole list. `set` and `params` return `true`, or `false` and a text. If an entry can't be used (no such file, a key other than `source` and `params`), the list stays as it was.
- **`params`** are the shader's `//!PARAM` values, by name: numbers, `true` or `false` (1 and 0), or a name for an `ENUM`. `player.shaders.params` changes only those given, for the shader with this `source`. `get` gives the values back as text.
- **Order**: shaders in the user's `config.toml` run first, then each plugin's, in the order the plugins were loaded.
- **Kept apart**: mpv tells shaders' params apart by file name. mps gives mpv a copy of each under a name of its own, so two plugins can both have a `sharpen.glsl`.
- **Param types**: `float`, `int`, `DEFINE`, and `ENUM` with `int` or `DEFINE`. The rest of what mpv's `gpu-next` knows (`uint`, `DYNAMIC`, `CONSTANT`) isn't there: mps draws with mpv's `gpu` renderer.
- **Mistakes in the GLSL** aren't noticed by `set`: mpv reports them in the log.
- Setting mpv's `glsl-shaders` with `player.set` asks for the [`mpv` permission](permissions.md).
