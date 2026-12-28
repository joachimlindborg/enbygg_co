---
title: Philips Hue
---

# Philips Hue

Philips Hue lights and sensors through a Hue Bridge, over the bridge's local API.

```toml
[[plugin]]
use = "hue"
host = "192.168.1.30"   # the Hue Bridge
```

| Setting | |
|---|---|
| `host` | The bridge's address. Required. The Hue app shows it under **Settings → My Hue system → Hue Bridge** |
| `port` | The bridge's HTTPS port (default 443) |

## Pairing

1. Add the section and save.
2. The log asks you to press the round link button on top of the bridge.
3. Press it. The lights and sensors appear within a few seconds. If you miss it, the log asks
   again.

enbygg gets its own key, saved in `config/.storage/enbygg.plugin.hue-<host>`, so the Hue app
and other systems paired with the bridge keep working.

## What you get

- **Lights:** on and off, brightness and colour temperature.
- **Sensors:** motion, temperature, light level, contact sensors.
- **Batteries** of the sensors and switches.
- **Dimmer switches and buttons:** each button's last press, as a sensor your rules can react
  to.

Lights have their Hue names and rooms, and changes arrive at once over the bridge's event
stream. A light that is switched off at the wall shows *unavailable*, as in the Hue app.

Colour (as opposed to colour temperature) isn't supported yet.
