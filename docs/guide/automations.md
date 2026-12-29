---
title: Automations
---

# Automations

Automations are files in `config/rules/`. Save one and it runs within a few seconds; there is
nothing to restart. There are two languages, run by one engine.

## Rules, in plain words

A `.rules` file says what should happen, the way you would say it:

```text
rule "Hallway light at night"
while motion in hallway and sun is down
  hallway light on
  keep 2 min after

when front door opens and nobody home
  notify phone "Front door opened while nobody is home!"

at 07:00 on weekdays
  kitchen ceiling on at 40%, warm
  coffee maker on for 20 min

when bathroom humidity goes above 70
  set ventilation to high
```

- **`while`** keeps something true as long as the condition holds, and undoes it after: the
  light is on while there is motion, and goes off 2 minutes after.
- **`when`** does something once, when the condition becomes true.
- **`at`** does something at a time of day, or at sunrise and sunset.
- Things are named the way you call them: `hallway light`, `sofa lamp`, `kitchen ceiling`.
  enbygg finds the entity by its name and room.

## Structured Text, as on a PLC

A `.st` file is a program in IEC 61131-3 Structured Text, the language of industrial PLCs. Its
variables are bound to entities:

```iecst
PROGRAM LivingRoom
VAR_INPUT  dark : BOOL; {entity 'sun.sun' is 'below_horizon'} END_VAR
VAR_OUTPUT lamp : BOOL; {entity 'light.living_room_lamp' brightness_pct := 50} END_VAR
VAR        hold : TOF; END_VAR
hold(IN := dark AND NOW_TOD() >= TOD#17:00:00, PT := T#10m);
lamp := hold.Q;
END_PROGRAM
```

Use it when a rule isn't enough: state machines, counters, timers that depend on each other,
control loops. Timers (`TON`, `TOF`, `TP`), edges (`R_TRIG`, `F_TRIG`), counters and the
standard functions work as the standard says.

Every `.rules` rule is translated to Structured Text, so both kinds follow the same timing. A
cyclic program runs only when something it reads changes or a timer is due, with the same
results as scanning every cycle and far less work.

## The PLC page

**PLC** in the sidebar manages your automations:

- every program, with its live values shown inside its own logic and timers counting down;
- start, stop and run once, and changing a value while it runs;
- an editor with syntax highlighting that checks as you type, explains the word under the
  cursor, and runs the file as soon as you save it;
- new files from templates filled in with your own devices;
- **Try it**: runs a file against simulated devices on its own clock (1×, 10×, 60×), so you can
  flip inputs and watch what would happen without touching anything real.

## When something is wrong

- **Errors name the line** and suggest a fix. `when hallway lite turns on` gets "did you mean
  `hallway light`", and `while front door opens` is told to use `when` (a door opening is a
  moment, not a state).
- In a `.rules` file, a rule with a problem is left out and the others run. A rule that names a
  device that hasn't appeared yet starts by itself when it does.
- A Structured Text file with an error leaves its previous version running.
- When two files drive the same device at the same time (`while` rules, bound outputs), the
  editor and the log say so before they fight over it.

## Learn more

- [The tutorial](../tutorial.md): from a first rule to a PLC program with timers, edges and
  counters.
- [The rules playground](https://joakimeriksson.github.io/enbygg/play/): the same engine in your
  browser, against a simulated house. Nothing to install.
- [PLC nodes](../plc-nodes.md): run a program on an ESP32 with relays and inputs, which keeps
  running when the network is down.
- [IEC 61131-3 conformance](../design.md#iec-61131-3-conformance): what of the standard is
  supported.
