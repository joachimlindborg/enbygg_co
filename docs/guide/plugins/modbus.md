---
title: Modbus
---

# Modbus

Ventilation units, heat pumps, inverters and energy meters often speak Modbus. enbygg reads them
in two ways:

- **Over the network (Modbus TCP)**, with this plugin: devices with an Ethernet port, and RS-485
  devices behind a Modbus TCP gateway (a cheap serial-to-Ethernet adapter, or an ESP32 running
  one).
- **Wired to an ESP32 PLC node**, which polls the device itself and keeps doing so when the
  network is down. See [PLC nodes](../../plc-nodes.md#modbus-devices-on-the-nodes-rs-485-port).

Both use the same device profiles and give the same entities.

```toml
[[plugin]]
use = "modbus"
host = "192.168.1.70"            # the device, or the RS-485 gateway
unit = 1                         # the Modbus address behind the gateway
profile = "systemair-residential"
name = "Ventilation"
room = "Utility room"
```

| Setting | |
|---|---|
| `host` | The device's or gateway's address. Required |
| `port` | Its TCP port (default 502) |
| `unit` | The device's Modbus address (default 1). Several devices behind one gateway each get a section with their own `unit` |
| `profile` | A built-in profile, see below |
| `register` | Registers to read, for a device without a profile |
| `name`, `room` | The device's name and room |
| `poll` | Seconds between reads (default 10) |
| `timeout_ms` | How long to wait for an answer (default 2000) |
| `offset` | When the manual's register numbers differ from the protocol's: protocol address = register + offset |
| `read_only` | `true` never writes to the device, whatever the profile allows |
| `allow_persistent_writes` | `true` allows writes the device saves to its EEPROM (off: EEPROM wears out) |

## Profiles

A profile says which registers a device has and what they mean. Profiles are files in the
source, [crates/enbygg-modbus/profiles](https://github.com/joakimeriksson/enbygg/blob/main/crates/enbygg-modbus/profiles).

**`systemair-residential`**: Systemair residential units with the older control board (VR, VTC,
VTR, VSR, "Modbus for Residential units" manual D24810):

- the fan level, as a choice of Off, Low, Normal, High and Auto (the only thing enbygg writes);
- fan speeds, and the airflow set for each level;
- the five temperatures, the set point and the frost protection level;
- the heaters, the heat-recovery rotor and its alarms, and defrosting;
- days to the next filter change, and the alarms.

The plugin reads the unit's model first. A register only some models have becomes an entity only
on those, so a VR and a VTC each get the defrosting entity that works on them. The model counts
once it reads the same twice in a row, a few seconds apart, so a unit that answers zeros for a
moment at start isn't taken for a VR 400. On a [PLC node](../../plc-nodes.md) the first reading is
used at once, because a node reports only when a value changes, but other models' entities are
deleted only once two readings agree. Entities of another model are removed, except ones you
renamed or put in a room: those stay, unavailable, take no commands, and you can delete them. The
profile never writes the register that saves settings to the unit's EEPROM.

## A device without a profile

List its registers in the section, with the same fields a profile uses:

```toml
[[plugin.register]]
key = "flow_temperature"
name = "Flow temperature"
register = 40008
type = "i16"          # u16 (default), i16, u32, i32, f32
scale = 0.1
unit = "°C"
device_class = "temperature"
```

Reads are grouped into as few requests as the device allows, and sent one at a time. A unit that
doesn't answer is logged once ("unit 7 does not answer: the gateway got no answer from that
unit"), and its entities turn *unavailable* until it answers again.

## Explore a device nobody documented

Set only `host` and `name`: the plugin connects and reads nothing, so you can explore. Two
actions help, under **Developer tools → Actions**. Both only read, and they take turns with the
normal polling.

**`modbus.find`** tries each unit address behind a gateway (`first` and `last`, default 1–247)
and lists the ones that answer. If none does, it says whether the gateway answered for them
(check the RS-485 wiring, speed and parity) or nothing did. If every address answers, it is a
plain Modbus TCP device, not a gateway.

**`modbus.scan`** reads a range of registers (`table`: `holding`, `input`, `coil` or `discrete`;
`first` and `last`, default 0–1999; `unit` for another device behind the same gateway) and lists
every register that answered, as unsigned, signed and hex.

To find which register is which: **scan, change one thing on the device (the fan level, a set
point), scan again.** The second answer's `changed` lists the registers that differ.

Addresses in the answer are protocol addresses, counted from 0. With an `offset`, each result
also gives its `register` number, which is what `[[plugin.register]]` takes. One scan reads at
most 10,000 registers.

With several Modbus devices, say which one with `instance`: its `name`, its `host` or its id.

## Try it without a device

```sh
cargo run -p enbygg-plugin-modbus --example sim_systemair
```

simulates a Systemair VTC 700 on port 5020. Point a section at `host = "127.0.0.1"`,
`port = 5020`.
