---
title: The configuration file
---

# The configuration file

Everything enbygg is set up with is in one file: `config/enbygg.toml`. enbygg writes it on the
first start. Edit it with any text editor. It is [TOML](https://toml.io): `[sections]`,
`key = value`, and `#` for comments.

What you change in the web interface (names, rooms, icons, dashboards, users, the energy setup) is
not in this file. enbygg keeps that in `config/.storage/`, see [Backups and upgrades](backups.md).

## Changes apply while enbygg runs

Save the file and enbygg reads it again within a few seconds. Nothing restarts except what
changed:

- a plugin section you changed restarts that plugin, with its entities kept;
- a new section starts a plugin, and a section you deleted stops one;
- a changed RS-485 device on a PLC node gets its new settings, and the node stays connected.

The log says what happened:

```text
INFO enbygg.toml: plugin shelly-192.168.1.40 restarted with its new settings
```

**A mistake changes nothing.** If the file doesn't read, names a plugin that doesn't exist or has
a device that doesn't check out, enbygg refuses the whole change, says what is wrong and keeps
running with what it had:

```text
ERROR enbygg.toml: plugin #3: no built-in plugin "shely" (this build has: p1, dirigera, …); the running config stays
```

Fix the file and save it again.

Some sections are still read only when enbygg starts. They are marked *next start* below, and
the log says so when you change one ("[http] changed: that part can't change live yet, so it
applies at the next start"). This is a
gap we are closing, not the way enbygg is meant to work.

To apply the file at once instead of waiting, open **Developer tools → YAML** and choose
**All YAML configuration** (the name comes from Home Assistant's interface; enbygg reads its own
file). It tells you what changed or what is wrong.

Automations are separate files and always reload by themselves: see
[Automations](automations.md).

## `[core]`: your home *(next start)*

```toml
[core]
location_name = "Home"
latitude = 59.33          # where you live: sunrise, sunset and `sun is down` depend on it
longitude = 18.07
elevation = 20            # metres above sea level
time_zone = "Europe/Stockholm"
unit_system = "metric"    # or "us_customary"
currency = "SEK"          # for energy prices
country = "SE"
language = "en"
radius = 100              # the home zone, in metres
# external_url = "https://home.example.com"   # how enbygg is reached from outside
# internal_url = "http://192.168.1.5:8123"    # and from home
```

| Key | Default |
|---|---|
| `location_name` | `"Home"` |
| `latitude`, `longitude` | `0.0`, `0.0`: set these, or the sun is in the wrong place |
| `elevation` | `0` |
| `time_zone` | `"UTC"`: an [IANA name](https://en.wikipedia.org/wiki/List_of_tz_database_time_zones) like `"Europe/Stockholm"` |
| `unit_system` | `"metric"` |
| `currency` | `"EUR"` |
| `country` | none |
| `language` | `"en"` |
| `radius` | `100` |
| `external_url`, `internal_url` | none; the phone app uses them, see [The phone app](phone-app.md) |

## `[http]`: the web interface *(next start)*

```toml
[http]
bind = "0.0.0.0"   # every network address; "127.0.0.1" for this machine only
port = 8123
```

`--port` on the command line wins over `port`.

## `[demo]`: the demo devices *(next start)*

```toml
[demo]
enabled = false
```

On by default, so a new enbygg has something to show: a few lights, a switch, sensors, a person
and a `notify.phone` that writes to the log. Turn it off once your own devices are in.

## `[[plugin]]`: your devices *(live)*

One section per hub, bridge or device, with `use` naming a plugin built into enbygg, or `wasm`
naming a WebAssembly plugin file:

```toml
[[plugin]]
use = "hue"
host = "192.168.1.30"

[[plugin]]
wasm = "plugins/my-device.wasm"   # relative to the config folder
host = "192.168.1.70"
```

The other keys are the plugin's own; each plugin's page lists them, and `enbygg plugins` prints
them for this build. All plugins: [Devices and plugins](plugins/index.md).

**Each section has an id**, made from the plugin and its `host` (`hue-192.168.1.30`), plus
`unit` for Modbus. enbygg keeps what a plugin saves under that id: the Hue key, the DIRIGERA
token, a pinned certificate. If a device gets a new address, set `id` to the old one so it keeps
its pairing:

```toml
[[plugin]]
use = "hue"
host = "192.168.1.31"      # the bridge's new address
id = "hue-192.168.1.30"    # keeps the key it was given
```

Two sections with the same id are refused; give one of them an `id`.

## `[mqtt]`: the built-in MQTT broker *(next start)*

```toml
[mqtt]
broker = true        # off by default
# bind = "0.0.0.0"
# port = 1883

[mqtt.users]         # logins for the devices that connect
zigbee2mqtt = "a-long-password"
```

With the broker on, Zigbee2MQTT, Tasmota devices and PLC nodes can connect to enbygg directly,
with no Mosquitto. Without `[mqtt.users]`, anyone on your network may connect, and the log warns
about it. enbygg's own plugins log in by themselves. Retained messages are kept in
`config/.storage/mqtt.retained`, so devices are back at once after a restart.

## `[history]`: what is recorded *(next start)*

```toml
[history]
enabled = true
budget_mb = 1024          # history never takes more than this
keep_raw = "30d"          # every reading
keep_5min = "1y"          # 5-minute averages
keep_hourly = "forever"   # hourly averages
flush = "1m"              # how often to write; longer is kinder to SD cards
downsample = "lttb"       # how graphs thin readings: "lttb", "minmax" or "none"
max_points = 2000         # most points a graph line gets
exclude = ["sensor.*_linkquality"]

[history.entity."sensor.*_power"]
min_interval = "30s"      # store at most one reading every 30 s (averages still see them all)

[history.entity."sensor.outdoor_temperature"]
keep_raw = "1y"

[history.entity."sensor.noisy_thing"]
record = false
```

Times are written `"30s"`, `"5m"`, `"12h"`, `"30d"`, `"2w"`, `"1y"`, `"forever"` or `"none"`. An
entity id can use `*` for any text. More in [History and graphs](history.md).

## `[rules]`: automations *(next start)*

```toml
[rules]
enabled = true
dir = "rules"       # the folder with .rules and .st files, inside the config folder
events = "exact"    # how cyclic PLC programs are run, see below
```

`events` is about Structured Text programs on a cyclic task:

- `"exact"` (default) skips the scans that would change nothing, with results identical to
  scanning every cycle.
- `"fast"` also runs a program at once when one of its inputs changes, between ticks.
- `"off"` scans every cycle, like a classic PLC.

The rule files themselves reload as soon as you save them.

## `[plc_nodes]`: ESP32 PLC nodes

```toml
[plc_nodes]
enabled = true              # turning it on applies live
# host = "192.168.1.10"     # another MQTT broker; without it, the built-in one
# port = 1883
# username = "enbygg"
# password = "…"
# firmware_port = 8124      # where nodes fetch firmware updates; 0 turns updates off

[[plc_nodes.modbus]]        # an RS-485 device on a node (live)
node = "Relay-1CH"
name = "Ventilation"
profile = "systemair-residential"
parity = "even"
```

Turning `[plc_nodes]` on and every `[[plc_nodes.modbus]]` device apply live. The broker
settings and `firmware_port` apply at the next start. All the settings of an RS-485 device are
in [PLC nodes](../plc-nodes.md#modbus-devices-on-the-nodes-rs-485-port).

## The configuration folder

| Path | What it is |
|---|---|
| `enbygg.toml` | This file |
| `rules/` | Your automations: `.rules` and `.st` files |
| `history/` | Recorded history |
| `.storage/` | What enbygg keeps for itself: users and logins, names and rooms, dashboards, plugin pairings, PLC node keys. Its files are readable by you only |
| `plugins/` | WebAssembly plugins, if you have any |
| `firmware/` | Firmware files for PLC nodes |

Start enbygg with `--config DIR` to use another folder.
