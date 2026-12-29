---
title: IKEA DIRIGERA
---

# IKEA DIRIGERA

IKEA's DIRIGERA hub, over its local API. No IKEA account or cloud is used.

```toml
[[plugin]]
use = "dirigera"
host = "192.168.1.40"
```

| Setting | |
|---|---|
| `host` | The hub's address. Required. Give the hub a fixed address in your router |
| `port` | The hub's API port (default 8443) |

## Pairing

1. Add the section and save.
2. The log asks you to press the action button on the bottom of the hub:

   ```text
   WARN press the action button on the bottom of the DIRIGERA hub at 192.168.1.40 to pair it with enbygg
   ```

3. Press it. Within a few seconds the devices appear.

The token the hub gives enbygg, and the hub's certificate, are saved in
`config/.storage/enbygg.plugin.dirigera-<host>`. Later connections accept only that certificate.
The IKEA Home smart app keeps working, and so does any other system paired with the hub.

- **A refused token** starts pairing again: press the button when the log asks.
- **A changed certificate** (after a factory reset, or another machine on the hub's address)
  stops the plugin, and the log says which file to delete to pair afresh.

## What you get

- **Lights:** on and off, brightness and colour temperature.
- **Plugs:** on and off, with power and energy where the plug measures them.
- **Sensors:** motion and occupancy, door and window, water leak, light level, and the air
  sensors' temperature, humidity, PM2.5, CO₂ and VOC index.
- **Batteries:** the battery level of every battery device.

Devices are named as in the IKEA app, and each IKEA room becomes an area the first time it is
seen, so rules can say `sofa lamp on` or `living room lights off`. Changes arrive at once over
the hub's event stream.

Blinds and speakers aren't supported yet.

The older form `[[dirigera]] host = "…"` still works.
