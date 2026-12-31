# Phases

The YAML block is authoritative; the prose after it is a mirror for reading. One command per
phase proves it: `hack/acceptance/phases.json` maps each gate to the script whose exit 0 means
met. A gate that does not exist yet ships as an always-red skeleton so nothing is green by
accident.

Each phase is one thin end-to-end slice with a proving command, and names the
[DESIGN.md](DESIGN.md) sections it rests on.

Conventions, shared with `tided-io/tided`: phases are `M<N>`, sub-phases `M<N>.<k>`; `.0` is a
spike whose findings are written back into `docs/DESIGN.md` §3, the middle numbers are
deliverables, the last is the gate. Deliverable ids are `M<N>.<k>-d<j>`, acceptance ids
`M<N>.<k>-a<j>`. Status: ✅ done, 🟡 in progress, ⛔ blocked, ⬜ todo. Nothing here carries a
date until it is done.

```yaml
schema: phases/v1
current_phase: M1
updated: 2026-12-29
updated_by: veronaimars
phases:
  - id: M0
    title: Walking skeleton — one page read through a guarded browser, for the keeper
    design: ["§2", "§3", "§4", "§5"]
    status: done
    done: 2026-12-26
    depends_on: []
    subphases:
      - id: M0.0
        title: Spike — a browser on two pipes behind the driver's proxy, one page read
        status: done
        deliverables:
          - id: M0.0-d1
            done: true
            desc: docs/DESIGN.md §3 records what the spike measured against Chrome 159 (the browser's own connections, what is left when the browser's pipe closes, which requests can be held, the status of a page moved by script) and the revision each finding caused
      - id: M0.1
        title: The driver — contract, guard, proxy, supervisor, session, shape
        status: done
        deliverables:
          - id: M0.1-d1
            done: true
            desc: "`tided-driver-browser` reads one request on standard input and writes one answer on standard output in the keeper's fetch-worker contract (§5.1), with shapes page, raw and json and captures snapshot and package (§5.6)"
          - id: M0.1-d2
            done: true
            desc: the browser's only route is a SOCKS5 proxy of the driver that connects to approved hosts and public addresses only (§5.2, §5.3)
          - id: M0.1-d3
            done: true
            desc: a supervisor ends the browser and removes its profile when the driver ends for any reason (§5.4)
          - id: M0.1-d4
            done: true
            desc: the status reported is that of the document committed in the top frame, taken only from a server's answer for it, and a refusal by the site is its status with no content (§5.5)
          - id: M0.1-d5
            done: true
            desc: failures are typed with the keeper's outcome classes and reasons (§5.1), and one trace line per run goes to standard error
          - id: M0.1-d6
            done: true
            desc: docs/design/m0-review.md records the independent review of the first build (one blocker, five major and two minor findings), the change made for each and the check that holds it
          - id: M0.1-d7
            done: true
            desc: the wait after the load event counts the one-shot timers a page set while it started, within fixed bounds and in plain sight, so that a page that loads its body from a timer is read with the body (§5.5); the trace says how the wait ended and what it waited for
          - id: M0.1-d8
            done: true
            desc: a selector that is waited for and is not in the page when the wait ends is answered as a `timeout` failure, and one the engine does not take as `invalid_request` before the site is asked for anything (§5.1, §5.5)
          - id: M0.1-d9
            done: true
            desc: a page that sends its frame on is followed within fixed bounds, five moves in a fetch and none to an address that was loaded twice, and its frame stays in place while it is read (§5.5)
      - id: M0.2
        title: gate — the driver alone, with a real browser
        status: done
        acceptance:
          - id: M0.2-a1
            met: true
            check: "`sh hack/acceptance/m0.sh` starts a loopback site and a canary listener, runs the release build of the driver as the keeper does (no HOME, its own scratch directory) for 50 cases, and prints `m0: PASS`: text and status, an `<aside>` that is part of the page read and one beside it left out, a form with controls named like its own properties read as any other, a script-built page, a body that a timer brings read with no wait named, a slow answer to a timer's request waited for, one that does not come given up after 10 s, a line of timers and a repeating timer that do not hold the wait, the bounds of the timer count as the page itself reads them, a selector that never appears answered as a timeout, a package read twice to the same bytes, links, redirects, 4xx and 5xx as status with no content, redirects to private and metadata addresses refused, a move by script followed, a page that goes on loading itself again loaded twice and read, a redirect to a page's own address and a form posted to it counted as no load of it, a page that keeps sending its frame on answered as a failure, a page that writes itself anew without end read, one that writes the page proper over itself read once that is done, a frame in the page taken for no move of it, one that goes on loading itself again loaded twice, worker requests held, the text a worker brings read, nothing loaded ahead of a visit, a host no held request named never reached with its control, byte limits, typed failures, a frame sent to an address that does not load answered as a failure, text a page does not show left out, in table cells and preformatted text too, a shadow tree in preformatted text read, half a character in a page's text, a tree too deep to walk, an answer when standard error is closed, loopback refused outside tests, the keeper's user agent on every request the site served, the browser ended and not asked to close, and no browser or profile left after a normal end, SIGTERM, a kill of the driver, a kill of its process group and a driver gone before the supervisor's first line"
            method: e2e
      - id: M0.3
        title: gate — the driver under a keeper
        status: done
        acceptance:
          - id: M0.3-a1
            met: true
            check: "`TIDED_BIN=<keeper> sh hack/acceptance/m0_keeper.sh` prints `m0_keeper: PASS`: a one-shot `tided fetch <url> -driver browser -json` is fetched with status 200; a page that loads its body from a timer is fetched with the body; 403, 404, 429, a redirect to a private address and a PDF come out typed with the keeper's next step; a selector that never appears and one the browser does not take come out as failures with the keeper's next step; the keeper's own reading and the driver's have the same words on six pages with notes and sidebars, which is named as not run for a keeper that leaves every `<aside>` out; three kept modules (text, package, selector wait) are stored and read back; a forced second sync stores no new version; no browser or scratch file is left"
            method: e2e
  - id: M1
    title: A second platform and a second engine
    design: ["§7", "§8", "§10"]
    status: todo
    depends_on: [M0]
    subphases:
      - id: M1.0
        title: Spike — the M0 gates on Linux with Chromium
        status: todo
        deliverables:
          - id: M1.0-d1
            done: false
            desc: both M0 gates run on Linux x86-64; what differs (sandbox, paths, process groups) is written into docs/DESIGN.md §3 and docs/user/limitations.md
      - id: M1.1
        title: An engine bench
        status: todo
        deliverables:
          - id: M1.1-d1
            done: false
            desc: a fixed page set and a harness that reads it through each candidate engine and records pages read correctly, time per page and peak memory, with the method and the raw results in the repository
      - id: M1.2
        title: An engine that is already running
        status: todo
        deliverables:
          - id: M1.2-d1
            done: false
            desc: a design note in docs/design/ that says how the guard holds for an engine the driver did not start, and the code that follows it; or a recorded decision that it cannot hold and the mode is not offered
      - id: M1.3
        title: An upstream proxy
        status: todo
        deliverables:
          - id: M1.3-d1
            done: false
            desc: the guard proxy can reach the web through an operator's proxy, with the address guard still applied to what the driver can see
      - id: M1.4
        title: gate
        status: todo
        acceptance:
          - id: M1.4-a1
            met: false
            check: "`sh hack/acceptance/m1.sh` replaces the skeleton and exits 0 on macOS and on Linux"
            method: e2e
  - id: M2
    title: A first release
    design: ["§7"]
    status: todo
    depends_on: [M1]
    subphases:
      - id: M2.1
        title: Built binaries
        status: todo
        deliverables:
          - id: M2.1-d1
            done: false
            desc: a tagged version with binaries for macOS (arm64, x86-64) and Linux (x86-64, arm64), each with a checksum, built by a script in hack/
      - id: M2.2
        title: An install path
        status: todo
        deliverables:
          - id: M2.2-d1
            done: false
            desc: the README's install step uses the released binary, and docs/user/quickstart.md is walked on a clean machine with the result recorded in docs/setup-review.md
      - id: M2.3
        title: gate
        status: todo
        acceptance:
          - id: M2.3-a1
            met: false
            check: "`sh hack/acceptance/m2.sh` replaces the skeleton and exits 0 against the released binary"
            method: e2e
```

## Mirror

| Phase | State | What it is | Proving command |
|---|---|---|---|
| M0 | ✅ done (2026-12-26) | One page read through a guarded browser, for the keeper | `sh hack/acceptance/m0.sh`, `sh hack/acceptance/m0_keeper.sh` |
| M1 | ⬜ todo | Linux, an engine bench, an engine that is already running, an upstream proxy | `sh hack/acceptance/m1.sh` (skeleton, red) |
| M2 | ⬜ todo | A tagged release with binaries and a checked install path | `sh hack/acceptance/m2.sh` (skeleton, red) |

M0 was checked on one system: macOS on Apple silicon with Chrome 159. Its gates have not run on
Linux; that is M1.0.
