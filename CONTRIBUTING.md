# Contributing to tided-browser

`tided-browser` is an open-source project of the TIDED program, licensed under
[Apache-2.0](LICENSE) and maintained by `@veronaimars`.

## What you need

A Rust toolchain with `rustfmt` and `clippy`, Python 3, and a Chromium-family browser (Chrome,
Chromium, Edge or Brave). For the keeper gate, a
[TIDED keeper](https://github.com/tided-io/tided) binary.

## Local proof gate (`hack/ci.sh`)

Hosted GitHub Actions workflows are intentionally absent. Run the single local gate before
opening or updating any pull request:

```sh
sh hack/ci.sh                      # the driver alone
TIDED_BIN=/path/to/tided sh hack/ci.sh   # with the keeper gate
```

`hack/ci.sh` verifies:

1. No `.github/workflows/` directory exists.
2. `sh hack/check.sh` passes (private-term scrub and the `hack/brand.py` naming rule).
3. `cargo fmt --check`, `cargo clippy --all-targets --locked -- -D warnings`,
   `cargo build --release --locked` and `cargo test --locked` pass, and on a host that is not
   Linux the Linux build type-checks when its target is installed.
4. Every completed gate in `hack/acceptance/phases.json` exits `0`, and skeleton gates stay
   honestly red (`TIDED-SKELETON`). The keeper gate needs a keeper binary; without one it is
   reported `NOT RUN` and the last line of the run says so.
5. Every commit carries a DCO `Signed-off-by:` trailer.

The real-browser gate starts your installed browser a few dozen times against a site on
loopback. It reaches no outside host. A pull request says which gates ran, on what system and
browser version, and reports anything skipped as `Not run (why)`.

## Commits and pull requests

1. **Conventional Commits:** `feat`, `fix`, `docs`, `test`, `refactor`, `perf`, `build`, `ci`, or `chore`; scope = the directory or module changed; imperative lowercase subject of 72 characters at most; one logical change per commit.
2. **Sign-off and staging:** Stage by explicit path. Sign every commit with `git commit -s` per the [DCO](DCO). Add no co-author or attribution trailers. See [GOVERNANCE.md](GOVERNANCE.md), [MAINTAINERS.md](MAINTAINERS.md) and [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).
3. **Pull request body:** Use [.github/PULL_REQUEST_TEMPLATE.md](.github/PULL_REQUEST_TEMPLATE.md) with sections in order: Summary, Gate, Merge preconditions, Review, Ledger, Checklist.
4. **Design first:** A change to what the driver reaches, returns or refuses updates [docs/DESIGN.md](docs/DESIGN.md) (or adds a note under `docs/design/`) in the same pull request, and updates `docs/PHASES.md` and `hack/acceptance/phases.json` when a gate completes.
5. **A guard change comes with its case:** a change to `src/guard.rs`, `src/proxy.rs` or the judging of requests in `src/session.rs` adds or changes a case in `hack/acceptance/m0_check.py` that fails without it.
6. **Clean-room rule:** Public sources with URLs, or measurements made here. Name no partner, sponsor or employer; refer to collaborators by handle.
7. **Brand rule:** Write **TIDED** in prose; lowercase `tided` is for commands, file names, repository slugs and `tided.io`.
8. **README modules:** The README's header and framed modules are rendered from `brand/readme/spec.json`. Change the spec and render again as [brand/README.md](brand/README.md) describes; the blocks between `markframe` comment markers are the renderer's.

## What will not be merged

A feature whose purpose is to get past a refusal by a site: fingerprint changes, challenge
solving, rotating addresses, or retries that ignore what the site said. See
[ROADMAP.md](ROADMAP.md).
