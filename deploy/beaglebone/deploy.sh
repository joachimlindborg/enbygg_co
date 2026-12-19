#!/bin/sh
# Copy enbygg to a BeagleBone over ssh and (re)start it as a systemd service.
#   deploy/beaglebone/deploy.sh debian@beaglebone.local
# Run build.sh and scripts/fetch-frontend.sh first. The frontend (large) is only
# sent when the board does not have the same version yet.
set -eu
HOST="${1:?usage: $0 user@host}"
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
HERE="$ROOT/deploy/beaglebone"
FRONTEND="$ROOT/.cache/frontend/hass_frontend"

[ -x "$ROOT/dist/bbb/enbygg" ] || { echo "no dist/bbb/enbygg: run deploy/beaglebone/build.sh" >&2; exit 1; }
[ -f "$FRONTEND/index.html" ] || { echo "no frontend: run scripts/fetch-frontend.sh" >&2; exit 1; }

VERSION="$(ls "$ROOT/.cache/frontend/wheel" | head -n 1)"
echo "$VERSION" > "$FRONTEND/.enbygg-version"
REMOTE_VERSION="$(ssh "$HOST" cat /opt/enbygg/hass_frontend/.enbygg-version 2>/dev/null || true)"

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
cp "$ROOT/dist/bbb/enbygg" "$HERE/enbygg.service" "$HERE/install-remote.sh" "$STAGE/"
if [ "$VERSION" != "$REMOTE_VERSION" ]; then
  echo "sending frontend $VERSION"
  cp -R "$FRONTEND" "$STAGE/hass_frontend"
fi

ssh "$HOST" 'rm -rf ~/enbygg-stage && mkdir ~/enbygg-stage'
tar -C "$STAGE" -czf - . | ssh "$HOST" 'tar -xzf - -C ~/enbygg-stage'
ssh -t "$HOST" 'sudo sh ~/enbygg-stage/install-remote.sh && rm -rf ~/enbygg-stage'
