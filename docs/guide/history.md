---
title: History and graphs
---

# History and graphs

enbygg records every change of every entity in `config/history/`, compressed to about 2 bytes a
reading. As readings get older it keeps averages instead:

| Age | What is kept |
|---|---|
| Up to 30 days | Every reading |
| Up to a year | 5-minute averages, with the lowest and highest value |
| Forever | Hourly averages, with the lowest and highest value |

A size budget, 1 GB by default, caps it all. When history outgrows it, the oldest readings go
first. There is no database to purge or repair, and a power cut loses at most the last minute.

## The Graphs page

**Graphs** in the sidebar shows any sensor over an hour or a year.

- Pick sensors by name or room. Sensors with the same unit share a graph.
- Choose a range, or drag across a graph to zoom in. Hover for the values.
- Long ranges show averages, with the lowest and highest values as a band around the line. A
  strip under each graph shows where it has every reading and where averages.
- **Download CSV** gives the readings in the range.
- The page also says how much room history takes, and how much is left of the budget.

## Home Assistant's pages

**History** and **Energy** in the sidebar, and the graph when you click an entity, are Home
Assistant's own pages, fed from the same store.

## Change what is kept

In `enbygg.toml` (applies at the next start):

```toml
[history]
budget_mb = 1024          # the most history may take
keep_raw = "30d"          # every reading
keep_5min = "1y"          # 5-minute averages
keep_hourly = "forever"   # hourly averages
flush = "1m"              # how often to write; longer is kinder to SD cards
downsample = "lttb"       # how graphs thin readings: "lttb", "minmax" or "none"
exclude = ["sensor.*_linkquality", "sensor.*_rssi"]

[history.entity."sensor.*_power"]
min_interval = "30s"      # store at most one reading every 30 s; averages still see them all

[history.entity."sensor.outdoor_temperature"]
keep_raw = "1y"           # every reading of this one for a year
```

- **`downsample`** decides how a graph with more readings than it has room for is thinned.
  `"lttb"` keeps the shape of the line with its peaks and dips; `"minmax"` keeps every highest
  and lowest value; `"none"` sends everything.
- **`exclude`** and `record = false` leave entities out. `*` stands for any text.
- **`min_interval`** is for sensors that report every second. Their averages still count every
  reading.

On a Raspberry Pi with an SD card, a longer `flush` (`"5m"`) means fewer writes.

## Try it with made-up data

```sh
cargo run --release -p enbygg-history --example seed_demo -- /tmp/try/config
enbygg --config /tmp/try/config
```

gives a week of history for the demo devices.
