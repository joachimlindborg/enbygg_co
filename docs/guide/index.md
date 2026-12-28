---
title: The enbygg guide
---

# The enbygg guide

enbygg runs your home: it talks to your lights, plugs, sensors, meters, heat pump and
ventilation, records what they do, and runs your automations. It is one small program, fast
enough for a Raspberry Pi, and it speaks Home Assistant's API, so you use Home Assistant's own app
and web interface with it.

This guide is for people who run enbygg at home. It is also built into enbygg: open
`http://<your enbygg>:8123/docs/`, and the help buttons in the web interface lead here.

## Start here

1. [Install and first start](install.md): get enbygg running and log in.
2. [The configuration file](configuration.md): everything enbygg is set up with lives in one
   file, `enbygg.toml`, and changes apply while enbygg runs.
3. [Add your devices](plugins/index.md): DIRIGERA, Hue, Zigbee2MQTT, Shelly, MQTT bridges,
   P1 meters, Modbus units.
4. [Write automations](automations.md): plain-word rules, or PLC programs when you want full
   control.

Coming from Home Assistant? Read [Coming from Home Assistant](coming-from-ha.md) first: most
things look the same, but some work differently on purpose.

## What enbygg is good at

- **Automations that read like what you mean.** `while motion in hallway and sun is down` /
  `hallway light on` / `keep 2 min after`. When that isn't enough, the same engine runs
  IEC 61131-3 Structured Text, the language of industrial PLCs, with real timers and counters.
- **No restarts.** Edit the configuration file, a rule or a program, and only what changed
  restarts, within a few seconds. A mistake is refused with what's wrong, and the running setup
  stays.
- **History that looks after itself.** Every reading is kept, compressed to about 2 bytes, with
  averages as it gets older and a size budget. Nothing to purge, no database to repair.
- **Your own hardware.** PLC programs can run on ESP32 boards with relays and RS-485, deployed
  and watched from enbygg.
- **Small and local.** No cloud, no account, no add-on store. Devices are reached on your own
  network.

## Where things are

| You want to… | Read |
|---|---|
| change a setting | [The configuration file](configuration.md) |
| see a sensor over a day or a year | [History and graphs](history.md) |
| follow your electricity and heat pump | [Energy and the heat pump](energy.md) |
| use enbygg on your phone, away from home | [The phone app and remote access](phone-app.md) |
| move enbygg to another machine | [Backups and upgrades](backups.md) |
| find out why something doesn't work | [When something is wrong](troubleshooting.md) |
| know what Home Assistant has that enbygg doesn't | [What enbygg leaves out](not-in-enbygg.md) |
