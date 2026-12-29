# Roadmap

Grouped by version. What a version contains is the promise; when it ships is not. Delivery state
lives in [docs/PHASES.md](docs/PHASES.md) (the phase ledger) and is proven by
`hack/acceptance/phases.json`; this file never claims more than the ledger does. The design
behind each phase is [docs/DESIGN.md](docs/DESIGN.md).

`tided-browser` is the browser driver of the TIDED program: it reads one page with a real engine,
for the keeper, through a guard the driver holds.

## v0.1 — one page, read through a guarded browser

- **M0 walking skeleton (done):** `tided-driver-browser` on the keeper's `fetch-worker`
  contract. Text with structure, a package with the rendered HTML, links, outline and the JSON
  the page loaded. Every connection through the driver's proxy, to approved hosts and public
  addresses only. The site's status reported as it was given. A supervisor that leaves no
  browser behind. Checked on macOS with Chrome by a 40-case real-browser gate and a keeper gate.
- **M1 a second platform and a second engine:** the M0 gates on Linux; a bench that reads one
  page set through each candidate engine and records pages read correctly, time and memory; use
  of an engine that is already running, with the guard still in force; an upstream proxy.
- **M2 a first release:** a tagged version, built binaries with checksums, and the install path
  checked on a clean machine.

## Later, not promised

- Windows.
- Reading inside frames the page embeds.
- A WebSocket or service worker to a host the page did not otherwise name.

## Not planned

Ways around a refusal by a site: fingerprint changes, challenge solving, rotating addresses,
retries that ignore a `Retry-After`. The driver reports what the site answered.
