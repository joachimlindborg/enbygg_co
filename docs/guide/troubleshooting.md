---
title: When something is wrong
---

# When something is wrong

Start with the log. Under systemd: `journalctl -u enbygg -f`. Started by hand: the terminal you
started it in. Start enbygg with `--verbose` for more detail.

Log lines say what is wrong, and most say what to do about it.

## enbygg doesn't start

| The log says | Do this |
|---|---|
| `Address already in use` | Another program uses the port, often Home Assistant on 8123. Set `[http] port`, or start with `--port 8125` |
| `enbygg.toml: …` with a line and column | The file has a typing error there. Fix it and start again |
| `no frontend; run scripts/fetch-frontend.sh` (the page says the web interface isn't installed) | Run `scripts/fetch-frontend.sh`, or point `--frontend` at the `hass_frontend` folder |

If something keeps making it fail, start with `--safe-mode`: enbygg starts with only the web
interface and history, so you can fix the configuration.

## A change in enbygg.toml did nothing

- Look for a line starting with `enbygg.toml:` in the log. It says what was applied, what was
  wrong, or which part applies only at the next start.
- A refused change leaves everything as it was. Fix the line it names and save again.
- `[core]`, `[http]`, `[mqtt]`, `[history]`, `[rules]` and `[demo]` apply at the next start
  ([why](configuration.md#changes-apply-while-enbygg-runs)).

## A device doesn't appear

- **Hue or DIRIGERA:** the log asks for the button to be pressed. Press it when it asks; if you
  missed it, it asks again.
- **"connection refused" or "timed out":** the address is wrong, or the device is on another
  network. Check that `host` answers: `ping 192.168.1.30`.
- **"certificate changed":** the hub was reset, or another machine has its address. The log
  names the file to delete in `config/.storage/` to pair again.
- **Zigbee2MQTT:** check that Zigbee2MQTT says it connected to the broker, and that its user is
  in `[mqtt.users]`.
- **MQTT devices:** an announcement with a template enbygg can't read is skipped, and the log
  names it ([why](plugins/mqtt.md#no-templates)).

## A device shows "unavailable"

Its plugin can't reach it right now, or the plugin has stopped. The log says which:

- a hub or bridge that went away is reconnected by itself, waiting longer each time;
- a plugin that crashed is restarted by itself; the line before says why it crashed;
- a Modbus unit that stops answering is logged once, with what to check.

Entities keep their names, rooms and history while unavailable, and come back by themselves.

## A rule doesn't do what I meant

- Open **PLC** in the sidebar. A file with an error is marked, with the line and what's wrong.
- Click the program to see its live values: which condition is false right now, and which timer
  is running.
- Use **Try it** to run the file against simulated devices and flip its inputs yourself.
- Two rules switching the same light at once? The PLC page and the log name both.

## Forgot the password

See [Users and logins](users.md#forgot-the-password).

## Still stuck

See [Getting help](help.md). Include the log lines from around the time it went wrong, with
passwords and tokens removed.
