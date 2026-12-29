# tided-browser — agent rules

This file routes coding agents to the repository rules and the local proof gate.

## Start here
1. Read [README.md](README.md), [docs/DESIGN.md](docs/DESIGN.md) and [docs/PHASES.md](docs/PHASES.md).
2. Check [CONTRIBUTING.md](CONTRIBUTING.md) before committing or opening a pull request.
3. Run `sh hack/ci.sh` locally before claiming green. There are no hosted `.github/workflows/` files; `hack/ci.sh` is the proof of record. The real-browser gate needs a Chromium-family browser; the keeper gate needs `TIDED_BIN`.

## Hard rules
- **Identity:** Push only under `veronaimars`. No real names, personal emails, private paths or vault paths anywhere in the repository.
- **Clean-room:** Everything here is written from public sources (with a URL per claim) or from measurements made here. Never name a partner, sponsor or employer; people are handles.
- **Brand rule (`hack/brand.py`):** Write **TIDED** in uppercase in prose; lowercase `tided` is for commands, file names, repository slugs and domains.
- **Commits & PRs:** Conventional Commits (closed set: `feat`, `fix`, `docs`, `test`, `refactor`, `perf`, `build`, `ci`, `chore`), imperative lowercase subject of 72 characters at most, one thing per commit, explicit path staging, `git commit -s`, zero co-author or attribution trailers.
- **Verification posture:** Mark every factual claim verified (how, when), reported (by whom) or inferred (from what). "Not run (why)" is legal; "should pass" is not.
- **Ledger & gates:** The YAML in `docs/PHASES.md` is authoritative; `hack/acceptance/phases.json` maps every phase to its script. A change to what the driver reaches, returns or refuses updates `docs/DESIGN.md` in the same change.
- **The guard:** `src/guard.rs`, `src/proxy.rs` and the judging of requests in `src/session.rs` decide what the browser may reach. A change there adds a gate case in `hack/acceptance/m0_check.py` that fails without it.
- **No evasion:** The browser runs under the keeper's user agent (`USER_AGENT` in `src/browser.rs`), so a site sees the client the keeper read `robots.txt` for. No disguise, challenge solving, address rotation or retries past a refusal. The driver reports what the site answered. What it runs in a page's own world stays in plain sight there: the timer count in `src/timers.js`, the look at that count, and the question whether a page has a reason to be loaded again. Nothing about them is hidden from the page.
- **Tests stay on loopback:** Gates and unit tests reach no outside host. Stop only the browser processes your own run started.
- **Licence:** Apache-2.0, DCO sign-off required.
