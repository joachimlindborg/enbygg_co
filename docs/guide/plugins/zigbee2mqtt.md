---
title: Zigbee2MQTT
---

# Zigbee devices through Zigbee2MQTT

[Zigbee2MQTT](https://www.zigbee2mqtt.io) runs a Zigbee USB stick and publishes every paired
device on MQTT, with what it can do. enbygg reads Zigbee2MQTT's own device list, so lights,
plugs and sensors appear with their names, units and availability, with no templates and
nothing to set up per device.

## Use enbygg as the broker

You don't need Mosquitto: turn on enbygg's built-in MQTT broker and give Zigbee2MQTT a login.

```toml
[mqtt]
broker = true              # listens on port 1883

[mqtt.users]               # without logins, anyone on your network may connect
zigbee2mqtt = "pick-a-long-password"
```

Then in Zigbee2MQTT's `configuration.yaml`:

```yaml
mqtt:
  server: mqtt://192.168.1.5:1883   # enbygg's address
  user: zigbee2mqtt
  password: pick-a-long-password
```

enbygg reads Zigbee2MQTT on its own broker by itself, with no `[[plugin]]` section. Zigbee2MQTT's
Home Assistant setting (`homeassistant:`) isn't needed.

## Or use the broker you have

```toml
[[plugin]]
use = "zigbee2mqtt"
host = "192.168.1.10"      # default: this machine
port = 1883
username = "enbygg"
password = "…"
# base_topic = "zigbee2mqtt"
```

| Setting | |
|---|---|
| `host`, `port` | The broker Zigbee2MQTT uses (default this machine, 1883) |
| `username`, `password` | A login for the broker, if it needs one |
| `base_topic` | Zigbee2MQTT's base topic (default `zigbee2mqtt`) |
| `client_id` | The MQTT client id (default `enbygg-` and a random part) |

## Names and rooms

A friendly name with a `/` puts the device in a room: `Kitchen/Ceiling` becomes the device
"Ceiling" in the Kitchen. Rename a device in Zigbee2MQTT and it is renamed in enbygg too.

## What you get

- **Lights:** on and off, brightness and colour temperature.
- **Switches and plugs**, with power and energy where they measure them.
- **Sensors:** temperature, humidity, pressure, light level, power, energy, battery, CO₂ and
  more.
- **Binary sensors:** motion, presence, contact, water leak, smoke, gas, vibration.
- **Remotes and buttons:** each press as an `action`, for rules.

A device that drops off the Zigbee network turns *unavailable*, and so does everything when the
bridge stops. A device removed in Zigbee2MQTT is removed in enbygg.

Covers, locks, thermostats and fans aren't supported yet; the log names each one it skips
("climate devices are not supported yet; skipping Radiator"). Lights are offered without colour
for now.

## Which Zigbee stick

Zigbee2MQTT's [supported adapters](https://www.zigbee2mqtt.io/guide/adapters/) list is the
reference. A Sonoff ZBDongle-E or -P, or an SMLIGHT SLZB-06 on the network, are common
choices.
