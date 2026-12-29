---
title: Shelly
---

# Shelly

Shelly plugs, relays and energy meters, over their local API: no cloud and no MQTT.

```toml
[[plugin]]
use = "shelly"
host = "192.168.1.40"
# name = "Dishwasher"   # else the name set in the Shelly app, else the model
# password = "…"        # if the Shelly asks for a login
# poll = 5              # seconds between readings, for Gen 1 devices
```

| Setting | |
|---|---|
| `host` | The Shelly's address. Required |
| `name` | A name for it (else the one set in the Shelly app, else the model) |
| `password` | The login password, if you set one on the Shelly (Gen 1 for now) |
| `poll` | Seconds between readings for Gen 1 devices (default 5) |

Add one section per Shelly.

## What you get

- **Each relay** as a switch.
- **Its meter:** power, and energy in kWh, ready for the [Energy page](../energy.md). Voltage and
  current where the device measures them.
- **The device itself:** its temperature, its Wi-Fi signal, and whether a firmware update is
  waiting.

First-generation devices (Plug S, 1PM, 2.5, EM, 3EM) are read every few seconds. Gen 2 and later
(Plus, Pro, Gen 3 and Gen 4) send each change at once over a WebSocket.

A plug that powers something that must stay on (a fridge, a freezer) can be switched off from a
dashboard by mistake. Hide its switch, or leave the plug out of dashboards and use only its power
sensor.
