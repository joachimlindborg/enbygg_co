---
title: Backups and upgrades
---

# Backups and upgrades

## What to back up

Everything enbygg knows is in the configuration folder, `config/`:

| Path | What you'd lose without it |
|---|---|
| `enbygg.toml` | Your plugins and settings |
| `rules/` | Your automations |
| `.storage/` | Users and logins, names, rooms and icons, dashboards, the energy setup, plugin pairings (the Hue key, the DIRIGERA token), PLC node keys |
| `history/` | Recorded history |
| `plugins/`, `firmware/` | WebAssembly plugins and node firmware you put there |

`.storage/` holds keys and tokens: keep the backup somewhere only you can read.

## Make a backup

enbygg writes every file whole (a new file, then a rename), so copying the folder while enbygg
runs gives a backup without half-written files:

```sh
tar czf enbygg-backup-$(date +%F).tar.gz -C /opt/enbygg config
```

The history in it is at most a minute older than the rest (`[history] flush`).

To make one every night, add the line to `crontab -e`, prefixed with `0 3 * * *`. On Proxmox, a
backup of the whole container (**Backup** in the container's menu) does the same.

## Restore, or move to another machine

1. Build or copy enbygg on the new machine, see [Install and first start](install.md).
2. Unpack the backup there, so the folder is `config/` again.
3. Start enbygg with `--config` pointing at it.

Everything comes back as it was: users, rooms, dashboards, pairings and history. If the new
machine has another address, update the address in any device that sends to enbygg (Zigbee2MQTT,
MQTT devices, PLC nodes).

## Upgrade

```sh
cd enbygg
git pull
cargo build --release
scripts/fetch-frontend.sh     # only if the release notes say the web interface changed
sudo systemctl restart enbygg
```

A new version of the program needs a restart; nothing else does. Your configuration folder is
read by the new version as it is. If a version changes how something is saved, the old files
are read and saved in the new form; keep the backup from before the upgrade until you've seen
it start.
