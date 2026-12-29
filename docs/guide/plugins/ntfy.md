---
title: Phone notifications
---

# Phone notifications through ntfy

[ntfy](https://ntfy.sh) is a free app for Android and iPhone. With this plugin, `notify phone "…"`
in a rule, or the `notify.phone` service, reaches your phone, at home or away.

```toml
[[plugin]]
use = "ntfy"
# name = "phone"       # the notifier: notify.phone
# topic = "…"          # made up for you on first start if left out
# host = "ntfy.sh"     # or your own ntfy server
```

| Setting | |
|---|---|
| `name` | The notifier's name (default `phone`, which gives `notify.phone`) |
| `topic` | The ntfy topic. Left out, enbygg makes up a long random one on the first start |
| `host`, `port` | The ntfy server (default `ntfy.sh`, port 443) |
| `http` | `true` for plain http, for an ntfy server on your own network |
| `token` | An access token, if your server needs one |

## Set it up

1. Install the ntfy app on your phone.
2. Add the section without a `topic`, and save.
3. The log prints the address to subscribe to. In the app, choose **Subscribe to topic** and paste
   it.

Anyone who knows a topic on ntfy.sh can read it, so keep it to yourself, or run your own ntfy
server.

## Send one

```text
rule "Water alarm"
when water in bathroom
  notify phone urgent "Water in the bathroom!"
```

`urgent` rings even when the phone is on silent; `high`, `low` and `quietly` also work. From the
`notify.phone` service, `data` takes `priority`, `tags` (emoji names, such as `warning`) and
`click` (a link to open).

A message that can't be delivered is tried again after 5 seconds, 30 seconds, 2 minutes and 10
minutes.

For two phones, add two sections with different `name`s: `notify.anna` and `notify.erik`.
