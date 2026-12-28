---
title: The phone app and remote access
---

# The phone app and remote access

## The app

Home Assistant's app for Android and iPhone works with enbygg:

1. Install **Home Assistant** from Google Play or the App Store.
2. When it searches for servers, choose **Enter address manually** and give
   `http://<enbygg's address>:8123`.
3. Log in with your enbygg user.

The app shows your dashboards and controls your devices, as in the browser.

What doesn't work yet: the app's own notifications, and the sensors it reports from the phone
(location, battery, steps). Those need a part of Home Assistant's API enbygg doesn't have yet.

## Notifications

For notifications, use [ntfy](plugins/ntfy.md): a free app, and one `[[plugin]]` section.
`notify phone "…"` in a rule then reaches your phone, at home or away, even when enbygg itself
can't be reached from outside.

## Reaching enbygg from outside

enbygg serves plain http on your home network. **Don't open port 8123 in your router**: anyone
on the internet could then try to log in, and your password would cross the internet
unencrypted. Use one of these instead.

**A VPN (recommended).** The phone joins your home network wherever it is, and enbygg needs no
change.

- [Tailscale](https://tailscale.com) or [ZeroTier](https://www.zerotier.com): install it on the
  enbygg machine (or the Proxmox host) and the phone, and use the address it gives the machine.
  Free for home use, nothing to open in the router.
- [WireGuard](https://www.wireguard.com) on your router, if it has it.

**A reverse proxy with https**, if you have a domain name. Caddy, nginx or Traefik in front of
enbygg gives it a certificate and forwards to port 8123. With Caddy:

```text
home.example.com {
    reverse_proxy 192.168.1.5:8123
}
```

Then set the address in `enbygg.toml`, so the app and links use it:

```toml
[core]
external_url = "https://home.example.com"
internal_url = "http://192.168.1.5:8123"
```

Use a long password for every user before you do this. See [Users and logins](users.md).
