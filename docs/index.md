---
title: enbygg
---

# enbygg

A small, fast home automation core in Rust. It speaks Home Assistant's API, so the Home
Assistant app and web interface work with it, and it is built to run on a Raspberry Pi.

Automations are meant to be easy: plain-word rules for everyday things, and IEC 61131-3
Structured Text, the language PLCs use, when you want full control. Both run in the same engine.

## Using enbygg

- **[The guide](guide/index.md)**: install it, set it up, add your devices, write automations.
  The same guide is built into enbygg, under **Docs** in the sidebar.
- **[Rules playground](https://joakimeriksson.github.io/enbygg/play/)**: write a rule or a PLC
  program and watch it run against a simulated house, in your browser.
- **[Tutorial](tutorial.md)**: from a first rule to a PLC program with timers, edges and counters.
- **[PLC nodes](plc-nodes.md)**: run Structured Text on an ESP32, deployed and watched from enbygg.

## Working on enbygg

- **[Architecture](architecture.md)**: how the server fits together.
- **[Design](design.md)**: goals, decisions and how each part works.
- **[Writing a plugin](writing-plugins.md)**: support a new device, built in or sandboxed.
- **[Contributing](https://github.com/joakimeriksson/enbygg/blob/main/CONTRIBUTING.md)**: building, testing, and where code goes.
- **[Source on GitHub](https://github.com/joakimeriksson/enbygg)**
