#!/bin/sh
# M0, the keeper's side: a TIDED keeper finds the driver, runs it for one-shot fetches and for
# kept modules, types its refusals, and stores an unchanged page as one version.
# Needs a keeper binary: TIDED_BIN names one, else `tided` on PATH. Without one the leg is not
# run and says so (exit 3).
set -eu
cd "$(dirname "$0")/../.."
ROOT=$(pwd)
PATH="$HOME/.cargo/bin:$PATH"; export PATH

T="${TIDED_BIN:-$(command -v tided 2>/dev/null || true)}"
if [ -z "$T" ] || [ ! -x "$T" ]; then
  echo "m0_keeper: not run (no keeper binary: set TIDED_BIN or put tided on PATH)"
  exit 3
fi

cargo build --release --locked >/dev/null 2>&1 || { echo "m0_keeper: the driver did not build"; exit 1; }

WORK=$(mktemp -d "${TMPDIR:-/tmp}/tided-browser-keeper.XXXXXX")
WORK=$(cd "$WORK" && pwd -P)
SITE_PID=""
cleanup() {
  [ -n "$SITE_PID" ] && kill "$SITE_PID" 2>/dev/null || true
  rm -rf "$WORK"
}
trap cleanup EXIT INT TERM

python3 -I "$ROOT/hack/acceptance/site.py" "$WORK/site.json" &
SITE_PID=$!
n=0
while [ ! -s "$WORK/site.json" ]; do
  n=$((n + 1))
  [ "$n" -gt 100 ] && { echo "m0_keeper: the test site did not start"; exit 1; }
  sleep 0.1
done
PORT=$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1]))["site"])' "$WORK/site.json")
SITE="http://127.0.0.1:$PORT"

# The keeper makes each driver's scratch directory under TMPDIR, so every profile of this run
# is under $WORK and the last check counts this run's browsers only.
mkdir "$WORK/tmp"
TMPDIR="$WORK/tmp"; export TMPDIR
TIDED_HOME="$WORK/home"; export TIDED_HOME
TIDED_ALLOW_LOOPBACK=1; export TIDED_ALLOW_LOOPBACK
# The keeper runs the driver from another directory, and CARGO_TARGET_DIR may be relative to
# this one.
TIDED_DRIVER_BROWSER="$(cd "${CARGO_TARGET_DIR:-target}/release" && pwd)/tided-driver-browser"
export TIDED_DRIVER_BROWSER

fail() { echo "FAIL  ${1}"; echo "m0_keeper: FAIL"; exit 1; }

# want FILE KEY=VALUE...: the JSON object in FILE has each key with that value.
want() {
  python3 -I -c '
import json, sys
d = json.load(open(sys.argv[1]))
for pair in sys.argv[2:]:
    k, v = pair.split("=", 1)
    got = d.get(k)
    if str(got) != v:
        sys.exit("%s: got %r, want %s in %r" % (k, got, v, {x: y for x, y in d.items() if x != "files"}))
' "$@"
}

# 1. A one-shot fetch names the driver and gets the page a script built, with its status.
"$T" fetch "$SITE/app.html" -driver browser -json >"$WORK/one.json" 2>"$WORK/one.err" || fail "one-shot fetch through the driver: $(cat "$WORK/one.err")"
want "$WORK/one.json" outcome=fetched status=200 driver=browser next=done || fail "one-shot answer"
python3 -I -c '
import base64, json, sys
f = json.load(open(sys.argv[1]))["files"][0]
text = base64.b64decode(f["content"]).decode()
sys.exit(0 if (f["path"], text) == ("index", "# Harbour prices\n- Mooring: 12\n- Slipway: 7\n") else "text: %r" % text)
' "$WORK/one.json" || fail "one-shot text"
echo "PASS  a one-shot fetch through the keeper reads a page a script built"

# A page that loads its body from a timer is read with the body, with no wait named.
"$T" fetch "$SITE/timer.html" -driver browser -json >"$WORK/timer.json" 2>"$WORK/timer.err" || fail "one-shot fetch of a page with its body on a timer: $(cat "$WORK/timer.err")"
want "$WORK/timer.json" outcome=fetched status=200 driver=browser next=done || fail "answer for a page with its body on a timer"
python3 -I -c '
import base64, json, sys
f = json.load(open(sys.argv[1]))["files"][0]
text = base64.b64decode(f["content"]).decode()
sys.exit(0 if (f["path"], text) == ("index", "# Harbour notice\nThe slipway is closed on Monday.\n") else "text: %r" % text)
' "$WORK/timer.json" || fail "text of a page with its body on a timer"
echo "PASS  a one-shot fetch through the keeper reads a body that a timer brings"

# The keeper reads a page twice under -auto and compares the words of both readings. On pages with
# notes and sidebars the plain fetch and this driver give the same ones. A keeper that is older
# than that rule leaves every <aside> out of a plain fetch, and has nothing to compare: the last
# line says so then.
SKIPPED=""
"$T" fetch "$SITE/asides/main.html" >"$WORK/plain.txt" 2>"$WORK/plain.err" || fail "a plain fetch of a page with a note: $(cat "$WORK/plain.err")"
if grep -q "Caution" "$WORK/plain.txt"; then
  for name in main role article none form share; do
    "$T" fetch "$SITE/asides/$name.html" >"$WORK/plain.txt" 2>"$WORK/plain.err" || fail "a plain fetch of /asides/$name.html: $(cat "$WORK/plain.err")"
    "$T" fetch "$SITE/asides/$name.html" -driver browser >"$WORK/driver.txt" 2>"$WORK/driver.err" || fail "/asides/$name.html through the driver: $(cat "$WORK/driver.err")"
    python3 -I -c '
import re, sys
plain, driver = (re.findall(r"[\w:.]+", open(p, encoding="utf-8").read()) for p in sys.argv[1:3])
sys.exit(0 if plain and plain == driver else "plain: %r\ndriver: %r" % (plain, driver))
' "$WORK/plain.txt" "$WORK/driver.txt" || fail "the keeper and the driver read other words on /asides/$name.html"
  done
  echo "PASS  the keeper and the driver read the same notes and leave out the same sidebars"
else
  SKIPPED=", with the notes and sidebars of both readings not compared: this keeper leaves every <aside> out"
  echo "NOT RUN  the same notes and sidebars in both readings"
fi

# 2. What the site or the driver refuses comes out of the keeper typed, with the next step.
refusal() {
  path=${1}; shift
  if "$T" fetch "$SITE$path" -driver browser -json >"$WORK/r.json" 2>/dev/null; then fail "$path was reported as fetched"; fi
  want "$WORK/r.json" driver=browser "$@" || fail "$path"
}
refusal /forbidden outcome=failed_permanent reason=forbidden status=403 next=stop
refusal /missing outcome=failed_permanent reason=not_found status=404 next=relocate
refusal /busy outcome=failed_retryable reason=rate_limited status=429 retry_after_s=7 next=wait
refusal /toprivate outcome=failed_permanent reason=redirect_refused next=stop
refusal /paper.pdf outcome=failed_permanent reason=content_type_mismatch
echo "PASS  refusals come out of the keeper typed, with the next step"

# A selector that is not in the page when the wait ends, and one the browser does not take as a
# selector: neither comes out of the keeper as a fetched page.
unmatched() {
  selector=${1}; shift
  if "$T" fetch "$SITE/static.html" -driver browser -wait-selector "$selector" -render-wait 600ms -json >"$WORK/r.json" 2>/dev/null; then fail "a page with nothing that matches $selector was reported as fetched"; fi
  want "$WORK/r.json" driver=browser "$@" || fail "selector $selector"
}
unmatched '#never' outcome=failed_retryable reason=timeout next=retry
unmatched 'p[' outcome=failed_config reason=invalid_request next=fix_config
echo "PASS  a selector that never appears comes out of the keeper as a failure, with the next step"

# 3. Kept modules: a page, a package and a page with a selector to wait for.
mkdir "$WORK/proj"
cat >"$WORK/proj/tided.toml" <<TOML
[project]
name = "browser-gate"

[[module]]
name = "harbour"
source = "$SITE/app.html"
schedule = "1h"
driver = "browser"
host_interval = "5ms"

[[module]]
name = "harbour-pack"
source = "$SITE/app.html"
schedule = "1h"
driver = "browser"
capture = "package"
host_interval = "5ms"

[[module]]
name = "late"
source = "$SITE/late.html"
schedule = "1h"
driver = "browser"
render_wait = "8s"
wait_selector = "#late"
host_interval = "5ms"
TOML
(cd "$WORK/proj" && "$T" sync -once >"$WORK/sync.out" 2>&1) || fail "sync: $(cat "$WORK/sync.out")"
content() { (cd "$WORK/proj" && "$T" read "$@") | python3 -I -c 'import json,sys; sys.stdout.write(json.load(sys.stdin)["content"])'; }
[ "$(content harbour)" = "# Harbour prices
- Mooring: 12
- Slipway: 7" ] || fail "kept module text: $(content harbour)"
[ "$(content harbour-pack -path text.txt)" = "$(content harbour)" ] || fail "package text"
(cd "$WORK/proj" && "$T" read harbour-pack) | python3 -I -c '
import json, sys
m = json.loads(json.load(sys.stdin)["content"])
ok = m["schema"] == "tided.capture-package/v1" and m["driver"] == "browser" and [a["path"] for a in m["artifacts"]] == ["data-01.json", "data.json", "outline.txt", "raw.html", "text.txt"]
sys.exit(0 if ok else "manifest: %r" % m)
' || fail "package manifest"
[ "$(content late)" = "Early text.
Late text." ] || fail "selector wait: $(content late)"
echo "PASS  kept modules are stored and read back, package and selector wait included"

# 4. An unchanged page fetched again is the same version.
(cd "$WORK/proj" && "$T" sync -once -force >"$WORK/sync2.out" 2>&1) || fail "second sync: $(cat "$WORK/sync2.out")"
(cd "$WORK/proj" && "$T" status -json) | python3 -I -c '
import json, sys
d = json.load(sys.stdin)
mods = d if isinstance(d, list) else d.get("modules", [])
got = sorted((m["name"], m["versions"]) for m in mods)
sys.exit(0 if got == [("harbour", 1), ("harbour-pack", 1), ("late", 1)] else "versions: %r" % got)
' || fail "an unchanged page became a new version"
echo "PASS  an unchanged page fetched again is the same version"

# 5. Nothing is left running. The count is shown to work first: a browser of this run is seen
# while a fetch is under way.
browsers() { ps -axo command= | grep -- "--user-data-dir=$WORK/" | grep -vc grep || true; }
"$T" fetch "$SITE/poll.html" -driver browser -json >"$WORK/poll.json" 2>/dev/null &
POLL=$!
seen=0
n=0
while [ "$n" -lt 50 ]; do
  n=$((n + 1))
  [ "$(browsers)" != "0" ] && { seen=1; break; }
  sleep 0.1
done
wait "$POLL" || fail "the fetch used for the count failed: $(cat "$WORK/poll.json")"
[ "$seen" = "1" ] || fail "the count saw no browser while a fetch was under way"
sleep 1
[ "$(browsers)" = "0" ] || fail "browser processes left: $(browsers)"
[ -z "$(ls -A "$WORK/tmp")" ] || fail "files left in the scratch directory: $(ls -A "$WORK/tmp")"
echo "PASS  no browser and no scratch file is left"
echo "m0_keeper: PASS$SKIPPED"
