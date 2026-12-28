---
title: WebAssembly plugins
---

# WebAssembly plugins

A plugin doesn't have to be built into enbygg. The same plugin code can be compiled to a
WebAssembly file (`.wasm`), which enbygg loads and runs sandboxed: it can reach only the
addresses its section allows, and can't read files or start programs.

```toml
[[plugin]]
wasm = "plugins/my-device.wasm"   # relative to the config folder
host = "192.168.1.70"
```

The other keys are the plugin's own, as for a built-in one. After replacing the file with a new
build, save `enbygg.toml` (or choose **Developer tools → YAML → All YAML configuration**): enbygg
sees that the file changed and restarts that plugin.

## Build the included plugins as WebAssembly

```sh
rustup target add wasm32-unknown-unknown   # once
scripts/build-plugins.sh                    # writes dist/plugins/*.wasm
```

Copy one to `config/plugins/` and use `wasm =` instead of `use =`.

## Write your own

A plugin is a small state machine: events come in (bytes arrived, an HTTP answer, a timer, a
command for one of its entities) and actions go out (add an entity, publish a state, connect,
send, set a timer). It never does I/O itself, so the same code runs built in, as `.wasm`, or in a
test with no network.

[Writing plugins](../../writing-plugins.md) walks through one from start to finish.
