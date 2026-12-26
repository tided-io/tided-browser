#!/bin/sh
# Single local proof-of-record commit gate for tided-browser. There are no hosted workflows:
# a green run of this script on the contributor's machine is the evidence a pull request cites.
#
#   TIDED_BIN=<keeper binary>   runs the keeper leg (M0.3); without a keeper it is reported
#                               "not run" and the last line says so.
set -eu

ROOT="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
cd "$ROOT"
PATH="$HOME/.cargo/bin:$PATH"; export PATH

echo "==> [ci] 1. workflow hygiene (no hosted GitHub Actions workflows)"
if [ -d ".github/workflows" ]; then
  echo "FAIL: .github/workflows must not exist; local hack/ci.sh is the gate of record" >&2
  exit 1
fi

echo "==> [ci] 2. private-term scrub and TIDED brand gate (hack/check.sh)"
sh hack/check.sh

echo "==> [ci] 3. Rust format, lints, release build and unit tests"
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo build --release --locked
cargo test --locked
# The driver is written for macOS and Linux. On a host that is not Linux the Linux build is
# type-checked when its target is installed; running it there is M1.0.
if [ "$(uname -s)" != "Linux" ]; then
  if command -v rustup >/dev/null 2>&1 && rustup target list --installed 2>/dev/null | grep -qx "x86_64-unknown-linux-gnu"; then
    cargo check --locked --target x86_64-unknown-linux-gnu
    echo "  type-checked for x86_64-unknown-linux-gnu"
  else
    echo "  note: target x86_64-unknown-linux-gnu not installed; Linux type-check not run"
  fi
fi

echo "==> [ci] 4. phase gates (hack/acceptance/phases.json)"
NOT_RUN_FILE="$(mktemp)"
trap 'rm -f "$NOT_RUN_FILE"' EXIT
python3 -I - "$ROOT" "$NOT_RUN_FILE" <<'PY'
import json, os, subprocess, sys

root, not_run_file = sys.argv[1], sys.argv[2]
with open(os.path.join(root, "hack", "acceptance", "phases.json"), "r", encoding="utf-8") as f:
    manifest = json.load(f)
gates = manifest.get("gates", {})
assert gates, "phases.json has no gates"
not_run = []
for gid, cfg in gates.items():
    script = cfg["script"]
    abs_script = os.path.join(root, script)
    assert os.path.isfile(abs_script), f"missing gate script: {script}"
    if cfg.get("skeleton", False):
        with open(abs_script, "r", encoding="utf-8") as sf:
            assert "TIDED-SKELETON" in sf.read(), f"skeleton gate {script} missing TIDED-SKELETON sentinel"
        res = subprocess.run(["sh", abs_script], cwd=root, capture_output=True, text=True)
        assert res.returncode != 0, f"FAIL: skeleton gate {gid} ({script}) exited 0; skeletons must stay red"
        print(f"  [{gid}] skeleton gate ({script}) -> honestly red (exit {res.returncode})")
        continue
    print(f"  [{gid}] running {script}...", flush=True)
    res = subprocess.run(["sh", abs_script], cwd=root)
    # Exit 3 is a gate saying a named prerequisite is absent on this machine.
    if res.returncode == 3 and cfg.get("optional_requires"):
        print(f"  [{gid}] NOT RUN ({script}: needs {', '.join(cfg['optional_requires'])})")
        not_run.append(gid)
        continue
    if res.returncode != 0:
        sys.exit(res.returncode)
    print(f"  [{gid}] PASS ({script})")
with open(not_run_file, "w", encoding="utf-8") as f:
    f.write(" ".join(not_run))
PY
NOT_RUN="$(cat "$NOT_RUN_FILE")"

echo "==> [ci] 5. DCO sign-off check"
if git rev-parse --verify HEAD >/dev/null 2>&1; then
  for sha in $(git rev-list HEAD); do
    if ! git show -s --format=%B "$sha" | grep -q '^Signed-off-by: '; then
      echo "FAIL: commit missing Signed-off-by trailer: $sha" >&2
      exit 1
    fi
  done
  echo "  all commits carry Signed-off-by trailer"
else
  echo "  no commits yet"
fi

if [ -n "$NOT_RUN" ]; then
  echo "==> [ci] GREEN, with gates not run: $NOT_RUN"
else
  echo "==> [ci] GREEN"
fi
