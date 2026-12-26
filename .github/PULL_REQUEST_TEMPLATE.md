## Summary

- What changed and why (one concise bullet per logical change).

## Gate

- Command run: `sh hack/ci.sh` (with `TIDED_BIN` set: yes / no)
- Result: `PASS` / `Not run (why)`
- System and browser: (for example macOS 26, Chrome 159)
- Measurements (every number backed by a command run for this change):

| Check | Measures | Result |
|---|---|---|
| `sh hack/check.sh` | Scrub and brand rule | |
| `cargo fmt --check`, `cargo clippy` | Format and lints | |
| `cargo test --locked` | Unit tests | |
| `hack/acceptance/m0.sh` | Real-browser gate | |
| `hack/acceptance/m0_keeper.sh` | The driver under a keeper | |

## Merge preconditions

- Base branch up to date, DCO sign-off on all commits, no `.github/workflows/`.

## Review

- Independent review status (or `Not yet reviewed`).

## Ledger

- `docs/PHASES.md` and `hack/acceptance/phases.json` rows updated (or `No phase transition`).

## Checklist

- [ ] Conventional Commits (`git commit -s`), explicit staging, no attribution trailers
- [ ] `sh hack/check.sh` clean (no private terms, TIDED brand rule)
- [ ] A change to what the driver reaches, returns or refuses updates `docs/DESIGN.md`
- [ ] A guard change comes with a gate case that fails without it
- [ ] Claims marked verified, reported, or inferred
