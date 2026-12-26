# Installing & Writing Plugins

**mps** loads every plugin from your configuration folder:

- **Where**: `~/.config/mps/plugins/<folder>/` (or `$MPS_CONFIG_DIR/plugins/<folder>/`). A folder with a `plugin.toml` in it is a plugin.
- **Installing one**: copy its folder there and start mps again.
- **Turning one off**: put a dot before its folder's name (`.core`).
- **When one doesn't load**: `~/.config/mps/mps.log` says why.

> [!NOTE]
> [`plugins/core/`](core/README.md) is the optional starter plugin that comes with mps. [docs/CORE_PLUGIN.md](../docs/CORE_PLUGIN.md) tells how to extend or replace it.

## Writing Your Own Plugin

1. Read the [Plugin Authoring Guide](../docs/GETTING_STARTED.md).
2. Create `plugin.toml` and `main.lua` in `~/.config/mps/plugins/my_plugin/`:

```toml
name = "my_plugin"
version = "0.1.0"

[dependencies]
mps = "[0.1,0.2)"
```

```lua
function plugin.load()
    shell.log.info("my_plugin loaded!")
end
```

3. Look things up in the [API Reference](../docs/API.md).
