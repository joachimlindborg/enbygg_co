#!/bin/sh
# Runs on the BeagleBone as root (deploy.sh does this). Installs what deploy.sh
# copied into this directory.
set -eu
S="$(cd "$(dirname "$0")" && pwd)"

id enbygg >/dev/null 2>&1 ||
  useradd --system --home-dir /var/lib/enbygg --shell /usr/sbin/nologin enbygg

install -d /opt/enbygg
install -m 755 "$S/enbygg" /opt/enbygg/enbygg.new
mv /opt/enbygg/enbygg.new /opt/enbygg/enbygg

if [ -d "$S/hass_frontend" ]; then
  rm -rf /opt/enbygg/hass_frontend.old
  [ -d /opt/enbygg/hass_frontend ] && mv /opt/enbygg/hass_frontend /opt/enbygg/hass_frontend.old
  mv "$S/hass_frontend" /opt/enbygg/hass_frontend
  rm -rf /opt/enbygg/hass_frontend.old
fi

install -m 644 "$S/enbygg.service" /etc/systemd/system/enbygg.service
systemctl daemon-reload
systemctl enable --quiet systemd-time-wait-sync.service 2>/dev/null || true
systemctl enable --quiet enbygg
systemctl restart enbygg
sleep 2
systemctl --no-pager status enbygg | head -n 12
