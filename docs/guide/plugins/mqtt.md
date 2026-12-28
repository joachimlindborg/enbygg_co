---
title: MQTT devices
---

# MQTT devices

Many bridges and firmwares announce their values on MQTT the way Home Assistant expects
(`homeassistant/…/config`): Tasmota, ESPHome with MQTT, OpenMQTTGateway, heat-pump bridges like
ThermIQ, home-made scripts. This plugin reads those announcements as plain data, so the sensors
appear by themselves with their names, units and device.

```toml
[[plugin]]
use = "mqtt"
host = "192.168.1.20"        # the broker the devices publish to
# username = "enbygg"
# password = "…"
# discovery_prefix = "homeassistant"
```

| Setting | |
|---|---|
| `host`, `port` | The MQTT broker (default this machine, 1883). Leave `host` out for enbygg's built-in broker |
| `username`, `password` | A login for the broker, if it needs one |
| `discovery_prefix` | Where devices announce themselves (default `homeassistant`) |
| `client_id` | The MQTT client id (default `enbygg-` and a random part) |

## What you get

- **Sensors**, numbers and text, and **binary sensors**, with their units, device classes and
  devices.
- **Availability:** a device that says it went offline turns *unavailable*, and so does one that
  stops publishing for longer than its `expire_after`, instead of showing an old value.
- Short key names (`stat_t`, `dev`, …) and the `~` topic base work.

## No templates

Home Assistant runs a small program for each value (`value_template`). enbygg doesn't. A template
that only picks a field, like `{{ value_json.temperature }}`, optionally followed by `| float`,
`| int` or `| round(1)`, is read directly. Anything more is skipped, and the log names the
announcement and its template, so you can ask the device's maker for a plain value.

## Read-only

Switches, lights, thermostats and the rest are listed in the log and left out: nothing is ever
sent to the devices. For lights and switches, use a plugin made for them ([Zigbee2MQTT](zigbee2mqtt.md),
[Shelly](shelly.md)).
