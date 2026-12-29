#!/bin/sh
# M0: the driver reads pages with a real browser on a loopback site, refuses what it must, and
# leaves nothing behind. Needs a Chromium-family browser (TIDED_BROWSER names one) and python3.
set -eu
cd "$(dirname "$0")/../.."
ROOT=$(pwd)
PATH="$HOME/.cargo/bin:$PATH"; export PATH

cargo build --release --locked >/dev/null 2>&1 || { echo "m0: the driver did not build"; cargo build --release --locked 2>&1 | tail -20; exit 1; }
# The driver is run from another directory, and CARGO_TARGET_DIR may be relative to this one.
DRIVER="$(cd "${CARGO_TARGET_DIR:-target}/release" && pwd)/tided-driver-browser"

WORK=$(mktemp -d "${TMPDIR:-/tmp}/tided-browser-gate.XXXXXX")
WORK=$(cd "$WORK" && pwd -P)
SITE_PID=""
cleanup() {
  [ -n "$SITE_PID" ] && kill "$SITE_PID" 2>/dev/null || true
  rm -rf "$WORK"
}
trap cleanup EXIT INT TERM

mkdir "$WORK/tmp"
python3 -I "$ROOT/hack/acceptance/site.py" "$WORK/site.json" &
SITE_PID=$!
n=0
while [ ! -s "$WORK/site.json" ]; do
  n=$((n + 1))
  [ "$n" -gt 100 ] && { echo "m0: the test site did not start"; exit 1; }
  sleep 0.1
done

if python3 -I "$ROOT/hack/acceptance/m0_check.py" "$DRIVER" "$WORK/site.json" "$WORK/tmp"; then
  echo "m0: PASS"
else
  echo "m0: FAIL"
  exit 1
fi
