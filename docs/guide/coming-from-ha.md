---
title: Coming from Home Assistant
---

# Coming from Home Assistant

enbygg speaks Home Assistant's API, so Home Assistant's web interface and phone app work with
it, and so do tools that use the API. But enbygg is not a copy of Home Assistant. It keeps what
works and leaves out what makes Home Assistant hard to live with.

## What stays the same

- **The web interface.** Dashboards, the entity list, areas, devices, history, the Energy page,
  your profile and themes look and work as you know them.
- **The phone app.** The Home Assistant app for Android and iPhone logs in to enbygg and shows
  your dashboards. Its notifications and phone sensors don't work yet. See
  [The phone app](phone-app.md).
- **Entities and services.** `light.kitchen`, `sensor.outdoor_temperature`,
  `light.turn_on` with `brightness_pct`: the same ids, states, attributes and services.
- **The API.** The WebSocket API and the REST API (`/api/states`, `/api/services/…`), so
  tools built on them work. Long-lived access tokens aren't there yet.
- **MQTT discovery.** Devices that announce themselves the Home Assistant way (Tasmota,
  ESPHome over MQTT, bridges) appear by themselves, see [MQTT devices](plugins/mqtt.md).

## What is different, on purpose

| In Home Assistant | In enbygg |
|---|---|
| Automations in YAML, or a form with triggers, conditions and actions | Rules that read like what you mean: `while motion in hallway and sun is down` / `hallway light on`. Or PLC programs in Structured Text. See [Automations](automations.md) |
| Jinja templates (`{{ states('sensor.x') \| float }}`) everywhere | No templates. Rules compare values directly; MQTT devices are read without them |
| Integrations set up in the interface, settings hidden in `.storage` | One file, `enbygg.toml`, that you can read, copy and keep in git |
| Restart Home Assistant after changing YAML | No restarts: the file, rules and programs apply within seconds |
| The recorder's SQLite database, purge settings, a database that grows and corrupts | History in a compressed store with a size budget, averages as it ages, nothing to repair. See [History and graphs](history.md) |
| Add-ons, HACS, a supervisor | Plugins built into enbygg, or WebAssembly plugins run sandboxed |
| Python, 500 MB+ of memory | One program, about 30 MB |

## What enbygg doesn't have

Voice assistants, the cloud service, add-ons, blueprints, scripts and scenes as separate
things, and most of Home Assistant's 3000 integrations. Some will come, some never will. The
list, and what to use instead: [What enbygg leaves out](not-in-enbygg.md).

## Moving over

There is no import from Home Assistant yet. Run enbygg next to Home Assistant on another port,
add your devices one by one, and move when enbygg does what you need:

1. Start enbygg on another port: `enbygg --port 8125`, or `[http] port` in `enbygg.toml`.
2. Add the hubs you have, see [Devices and plugins](plugins/index.md):
   - **Hue and DIRIGERA** pair with enbygg separately. Home Assistant keeps its own pairing,
     so both work at once.
   - **Zigbee2MQTT and MQTT bridges**: point enbygg at the same broker Home Assistant uses.
   - **Shelly and P1 readers** are read over the network, by both at once.
3. Write your automations again as rules. Most become two or three lines; the
   [tutorial](../tutorial.md) shows how.
4. Turn Home Assistant's automation off, check that enbygg's rule does the job, and go on to
   the next.

Rooms come with the devices where the hub knows them (DIRIGERA's rooms, Hue's rooms,
`Kitchen/Ceiling` names in Zigbee2MQTT).
