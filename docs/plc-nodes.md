# PLC nodes: Structured Text on an ESP32

A PLC node is an ESP32 that runs one of your Structured Text files itself, like a real PLC: it
reads its pins, runs the program, writes its pins, and keeps doing so when enbygg or the
network is down. You write, deploy and watch the program on enbygg's PLC page.

The design and the reasons for it are in [design.md](design.md#plc-programs-on-esp32-nodes).

## Turn it on

PLC nodes talk to enbygg through an MQTT broker. In `config/enbygg.toml`, either use enbygg's
own broker:

```toml
[mqtt]
broker = true

[plc_nodes]
enabled = true
```

or one you already have (Mosquitto, say):

```toml
[plc_nodes]
enabled = true
host = "192.168.1.10"
username = "enbygg"     # if the broker asks for a login
password = "…"
```

Save the file. Turning on `[plc_nodes]` applies at once; turning on the built-in broker
(`[mqtt]`) and changing the broker settings apply at the next start. The log says
`plc nodes: connected to the MQTT broker`.

## Give a node its key

Every program and command enbygg sends a node is signed, and the node refuses anything that
isn't, so nobody else on your network can make your pump run. Each node has its own key,
derived from one secret enbygg keeps in `config/.storage/enbygg.plc_nodes`. Print a node's key
with its id (the id the node shows when it starts, usually its MAC address):

```sh
enbygg plc-key a0b1c2d3e4f5
```

and set it on the node together with its Wi-Fi settings. A node without a key accepts
unsigned programs; the PLC page marks it as not secured.

## Write a program for it

Put `{node 'name'}` before `PROGRAM`, and use the node's pins with `AT`:

```
{node 'Pump house'}
{task 'cyclic' interval := T#100ms}
PROGRAM Pump
VAR
  level AT %IW0 : INT;      (* input word: the tank level *)
  stop  AT %IX0.1 : BOOL;   (* input bit: a button *)
  pump  AT %QX0.0 : BOOL;   (* output bit: a relay *)
END_VAR
VAR RETAIN
  starts : INT;             (* kept across power cuts *)
END_VAR
VAR
  fill : SR;
  started : R_TRIG;
END_VAR
fill(S1 := level < 30 AND NOT stop, R := level > 70 OR stop);
pump := fill.Q1;
started(CLK := pump);
IF started.Q THEN starts := starts + 1; END_IF
END_PROGRAM
```

`%IX` is an input bit, `%IW` an input word, `%QX` an output bit, `%QW` an output word. The
node lists which pins it has; deploying a program that uses one it doesn't have is refused,
with the reason.

A node program can also read and control enbygg's devices, with `{entity '…'}` as in any
program. enbygg sends the node the states it reads, and carries out its calls, but only for
the devices that program declares.

On the PLC page, **New file → Structured Text → Program for a PLC node** starts one for you
with the node's pins filled in.

## What happens when you save

1. enbygg checks the program. A mistake is shown in the editor, and nothing is sent.
2. enbygg signs it and sends it to the node. If the node hasn't connected yet, the program
   waits and is sent when it does.
3. The node checks it again, compiles it, and starts it. If it already ran a program by the
   same name, it changes over between two scans and keeps the values of its variables.
4. The PLC page shows **running on Pump house**, the pins, and the program's values live.

The node keeps the program in its flash, so after a power cut it starts again by itself,
before it even has Wi-Fi.

## Watch and control it

The file's **Online** view shows:

- the node: running, stopped or stopped by an error, its board, firmware and uptime;
- its pins, live, with **Force** to hold a pin at a value (for testing wiring) and
  **Release** to let the program drive it again;
- the program's variables and its logic with live values, as on any PLC page;
- **Stop** and **Run**. Stopped, the node puts every output at its safe value (off, unless
  the node's configuration says otherwise).

Each node is also a device in enbygg, with three entities you can use on dashboards and in
rules:

| Entity | What it is |
|---|---|
| `sensor.<node>_plc` | running, stopped, faulted, no_program or offline |
| `switch.<node>_program_running` | runs or stops its program |
| `binary_sensor.<node>_problem` | on when the node is offline, stopped by an error, has a forced pin, or isn't secured |

For example, an easy rule:

```
when pump house problem turns on
  notify phone "The pump house PLC needs a look"
```

`sensor.<node>_plc` also says how the node itself is doing, in its attributes: `firmware` (the
version and the build's commit), `reset_reason` (why it last started: `power on`, `software`,
`watchdog`, `brownout`, `crash`, …), `rssi` (the Wi-Fi signal in dBm; below about -80 expect
trouble), `slot` (the firmware slot, `ota_1, new` while an update is on trial), `warnings` (the
last ten, with the uptime they came at) and `update` (how the last firmware update went).

## Look after a node from here

Boards with the OTA partition table (the Waveshare Relay-1CH, see
[firmware/plc-node](https://github.com/joakimeriksson/enbygg/blob/main/firmware/plc-node/README.md)) can be
looked after without USB once they are on the network. All of it is signed with the node's key,
and a node without a key refuses it.

**Update its firmware.** Put the app image in `firmware/` next to `enbygg.toml`, named after the
board (`waveshare-esp32s3-relay-1ch.bin`), and call `plc_nodes.update_firmware` with
`node: Relay-1CH` (or `file:` another name). enbygg reads the version from the image, serves it
on port 8124 (`[plc_nodes] firmware_port`; 0 turns updates off, the rest stays) and tells the node its size and
SHA-256. The node fetches it from the broker's host into its other slot, refuses it unless the
hash matches, and restarts into it. The new firmware has five minutes to reach the broker; if it
does not, or if it crashes first, the node goes back to the old one and says so in `warnings`.
Only images enbygg offered are served, by their hash; use the app image, not a merged one.

**Change its Wi-Fi or broker.** `plc_nodes.settings` with `node` and any of `wifi_ssid`,
`wifi_pass`, `mqtt_host`, `mqtt_port`, `mqtt_user`, `mqtt_pass`. The passwords travel hidden
with the node's key. The node restarts with the new settings, keeps them once they reach the
broker, and goes back to the old ones if they do not within two minutes (or after a second
restart). Its key and name stay on the console.

**Restart it.** `plc_nodes.command` with `cmd: reboot`.

## Try it without hardware

A simulated node runs the same node code on your computer, with a tank instead of pins
(`%IW0` level, `%IX0.0` a button, `%QX0.0` the pump, `%QX0.1` a lamp):

```sh
cargo run -p enbygg-plc-nodes --example sim_node -- \
  --host 127.0.0.1 --port 1883 --id sim-tank --key "$(enbygg plc-key sim-tank)"
```

It appears on the PLC page as **Simulated tank**. Save a file with `{node 'Simulated tank'}`
and watch the level rise and fall.

## Modbus devices on the node's RS-485 port

A node with an RS-485 port (the StamPLC's PWR-485) can poll Modbus RTU devices itself: a
ventilation unit, a heat pump, an energy meter. It uses the same profiles as the
[Modbus plugin](guide/plugins/modbus.md) ([the profiles](https://github.com/joakimeriksson/enbygg/blob/main/crates/enbygg-modbus/profiles)), and keeps polling when Wi-Fi or enbygg is
down. In `enbygg.toml`:

```toml
[[plc_nodes.modbus]]
node = "StamPLC"                     # the node, by name or id
name = "Ventilation"
profile = "systemair-residential"
# unit = 1                           # the device's Modbus address
# baud = 9600                        # parity = "none", stop_bits = 1 (one setting per bus)
# poll = 10                          # seconds between reads
# room = "Utility room"
# read_only = true                   # never write, whatever the profile allows
```

What happens:

- The device's entities exist as soon as enbygg starts (`sensor.ventilation_supply_air_temperature`,
  `select.ventilation_fan_level`, …), unavailable until the node reports.
- enbygg sends the node the profile's registers, signed like a program. The node saves them, so
  after a power cut it polls again without the server.
- The node reads the registers in as few requests as the profile allows, and sends enbygg only
  the values that changed. A unit that stops answering goes unavailable, with a log line that
  says what to check.
- Choosing a fan level in enbygg goes to the node as a signed write; the node writes the
  register and reads it back.
- **A program on the node reads and commands these entities locally**: a program with
  `{entity 'sensor.ventilation_outdoor_air_temperature'}` and
  `CALL_SERVICE('select.select_option', 'select.ventilation_fan_level', '{"option":"Low"}')`
  gets its values from the bus and writes to the unit directly, also when the network is down.
  The same program on the server goes through enbygg instead.

**Wiring the StamPLC's PWR-485** (HT3.96, 4 pins; from M5Stack's schematic):

| Pin | Signal |
|---|---|
| 1 | GND |
| 2 | The board's supply voltage, out: **leave it unconnected** unless the device is meant to be powered from it |
| 3 | A |
| 4 | B |

Connect A to the device's A (sometimes "D+" or "+") and B to its B ("D−", "−"). If nothing
answers, swapping A and B is the first thing to try: makers disagree on the names. The slide
switch next to the connector adds 120 Ω termination: turn it on when the StamPLC is at one end
of a long cable; on a short cable to one device it usually works either way.

The Waveshare ESP32-S3-Relay-1CH has the same port on its A+ and B- terminals
([firmware/plc-node](https://github.com/joakimeriksson/enbygg/blob/main/firmware/plc-node/README.md)).

### Find a device's registers: scan

For a device without a profile, or to check that an older model uses its profile's registers,
scan it. A scan only reads. Set the device up without a profile; the node polls nothing from it
until it has registers:

```toml
[[plc_nodes.modbus]]
node = "StamPLC"
name = "Ventilation"
unit = 1                 # baud, parity and stop_bits as for any device on this bus
```

Then call `plc_nodes.modbus_scan` (Developer tools → Actions, or the API) with
`device: Ventilation`, and optionally `table` (`holding`, the default, `input`, `coil` or
`discrete`), `first` and `last` (0–1999 by default) and `unit` (another address on the same bus).

- The node reads the range 50 registers at a time. Where the device refuses a read, it tries
  pieces of 8 and then single registers, so a range with gaps costs about one read per missing
  register. At 9600 baud, 2000 registers take from a few seconds to a minute or two.
- The answer lists every register that answered, as unsigned, signed and hex: whether 215 means
  21.5 °C or 215 rpm is for you to tell.
- **Scan, change one thing on the device (the fan level, a setpoint), scan again**: the second
  answer has `changed`, the registers that differ. That is usually how you find which register is
  which.
- A unit that does not answer stops the scan after three reads, with the usual advice (wiring,
  address, speed). One scan runs at a time per bus; the polling of other devices goes on around
  it.

Turn what you find into `register` entries next to the device (or into a profile for your model).
For a device on Modbus TCP, or behind a TCP gateway, the Modbus plugin has the same two services,
`modbus.find` and `modbus.scan` (see [Modbus](guide/plugins/modbus.md#explore-a-device-nobody-documented)).

### Find the devices on a bus

Not sure of a device's unit address, or its speed? `plc_nodes.modbus_find` with `node: Relay-1CH`
tries each unit address on the node's bus (1–247, or `first`/`last`) by reading one holding
register (`address`, default 0), and lists the units that answer: with a value, or with a
refusal, which also means something is there. It takes about two minutes for all 247 units.

With `speeds: true` it also tries 2400–115200 baud and even and odd parity, at units 1–16 unless
you give others, and the answer says at which settings each unit answered. The node goes back
to the bus's own settings afterwards. The node needs a `[[plc_nodes.modbus]]` device on it for
its bus to be open; one without a profile is fine.

If nothing answers, the answer says what to check: A and B swapped, GND, termination, and
whether the device's Modbus is turned on.

## Real hardware

The firmware is in [`firmware/plc-node`](https://github.com/joakimeriksson/enbygg/blob/main/firmware/plc-node/README.md): Rust on ESP-IDF, for
the ESP32-S3, either generic pins or the M5Stack StamPLC with its relays, buttons, screen and
RS-485 port. Flash it, then set it up over
its serial console:

```text
set wifi_ssid Home
set wifi_pass a-secret
set mqtt_host 192.168.1.10
set key …              (from `enbygg plc-key <id>`; `show` prints the id)
set name Pump house
reboot
```

It runs on a real StamPLC (relays, buttons, screen, deploy and live values tested); its RS-485
port is tested against a simulated unit, and on a real device next.
