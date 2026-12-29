---
title: Users and logins
---

# Users and logins

## The owner account

enbygg makes one account on its first start: the owner, with the username `admin` and a random
password printed in the log. Choose the password yourself by starting enbygg the first time with
`ENBYGG_ADMIN_PASSWORD=…`.

Change the password under **Profile** (your name at the bottom of the sidebar) →
**Change password**. Use a long one, above all if enbygg can be reached from outside your home
(see [Reaching enbygg from outside](phone-app.md#reaching-enbygg-from-outside)).

Each browser and phone that logs in gets its own login, which lasts until you log out there.

## More users

Adding more users (one for each person in the house, or a guest account with fewer rights)
isn't possible yet. Until it is, everyone shares the owner account.

## Forgot the password

enbygg has no password reset by e-mail; there is no account anywhere but on your own machine. To
make a new owner account:

1. Stop enbygg.
2. Delete `config/.storage/enbygg.auth`. This logs out every browser and phone, and removes the
   account. Nothing else is lost: devices, rooms, dashboards, rules and history stay.
3. Start enbygg with `ENBYGG_ADMIN_PASSWORD=<a new password>`. It makes the `admin` account
   again with that password.

## Who can do what

The owner can do everything. Some actions are only ever for an administrator: changing
automations from the PLC page and the `rules.*` actions, and changing a PLC node (its program,
settings or firmware) or searching its bus, the `plc_nodes.*` actions apart from listing and
watching nodes. A user without administrator rights (when more users come) can use the
dashboards but not change those.

## MQTT logins

Devices that connect to the built-in MQTT broker log in with the users under `[mqtt.users]` in
`enbygg.toml`, which are separate from the people who log in to the web interface. See
[The configuration file](configuration.md#mqtt-the-built-in-mqtt-broker-next-start).
