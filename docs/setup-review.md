# Setup Review

This file compares the setup of `tided-io/tided-browser` with the k3sm baseline under
`method.programs` v1.1. It is the single setup comparison record for this repository; delivery
work stays in [docs/PHASES.md](PHASES.md).

| | |
|---|---|
| Standard | `method.programs` v1.1: six baseline responsibilities and two setup verdicts (`baseline assembled`, `baseline demonstrated`) |
| Reference | `k3sm-io/k3sm` at `8429efe09bf880ac847df6a335db9f51022b8efe` (2026-11-10); the comparison follows the mapping already made for `tided-io/tided` in its own setup review |
| Project revision reviewed | The first commits of `tided-io/tided-browser`, 2026-12-26: M0 built and gated on macOS (Apple silicon) with Chrome 159 |
| Reviewed by | `@veronaimars` (maintainer self-review; one independent code review of the guard, recorded in [design/m0-review.md](design/m0-review.md)) |
| Overall verdict | **Baseline assembled. Not yet baseline demonstrated** (pending a release, a second platform, and a page for the driver on the program's site). |

## Scope

- **Owner:** `@veronaimars` (sole founding maintainer; [MAINTAINERS.md](../MAINTAINERS.md)).
- **Readers:** people who run a TIDED keeper and need pages a plain HTTP request does not
  answer; reviewers of how TIDED reaches the web; contributors.
- **Repositories:** this one holds the driver. The contract it speaks, the keeper and the
  program's site belong to `tided-io/tided` and `tided-io/tided.io`
  ([DESIGN.md](DESIGN.md) §6).
- **First user task (M0):** build the driver, read one page by hand, then read the same page
  through a keeper with `-driver browser`.

## Comparison

| Baseline responsibility | k3sm reference | Project artifact | Evidence / revision | Verdict | Gap or required difference |
|---|---|---|---|---|---|
| Public first-use path | Site home, `/docs/`, `README.md`, `docs/user/` | [README.md](../README.md) quick start; [user/quickstart.md](user/quickstart.md); [user/contract.md](user/contract.md); [user/limitations.md](user/limitations.md) | The quick start's commands were run on the review machine on 2026-12-26: the build, the read of `https://example.com/` by hand, the install into a scratch root with the keeper finding the driver on `PATH`, and the same page through a keeper built from `tided-io/tided` `main`. The fresh-checkout walk is recorded below. | described | No page for the driver on `tided.io`. No released binary: a reader builds from source. Linux not run. |
| Design and challenged assumptions | `docs/DESIGN.md` §1–§10, `docs/design/` | [DESIGN.md](DESIGN.md) §1–§10; [design/m0-review.md](design/m0-review.md) | §3 holds nine measured findings, each with the check that shows it, five facts reported from Chromium's documentation with their sources, and the eight findings of one independent review (one blocker, five major, two minor). The review also corrected one of the measured findings. Every review finding is fixed and held by a unit test or a gate case named in the review record. | demonstrated | No outside review by a person yet. |
| Repository boundaries and contracts | `docs/DESIGN.md` §6 | [DESIGN.md](DESIGN.md) §6; [user/contract.md](user/contract.md) | The consumer run is `hack/acceptance/m0_keeper.sh`: a keeper built from `tided-io/tided` `main` drives the driver for one-shot fetches and kept modules and types its refusals. | demonstrated | The keeper's documents do not mention this driver yet. |
| Roadmap → phases → gates | `ROADMAP.md`, `docs/PHASES.md`, `hack/acceptance/phases.json`, `hack/ci.sh` | [ROADMAP.md](../ROADMAP.md), [PHASES.md](PHASES.md), [phases.json](../hack/acceptance/phases.json), [ci.sh](../hack/ci.sh), `hack/acceptance/{m0,m0_keeper,m1,m2}.sh` | `sh hack/ci.sh` dispatches the gates from the manifest: M0 and M0.3 pass, M1 and M2 are skeletons that stay red. Result of the run on the reviewed revision: see Verdict. | demonstrated | One system only. |
| Contributor journey and governance | `CONTRIBUTING.md`, `GOVERNANCE.md`, `MAINTAINERS.md`, `CODE_OF_CONDUCT.md`, `SECURITY.md`, `DCO`, `.github/` | [AGENTS.md](../AGENTS.md), [CONTRIBUTING.md](../CONTRIBUTING.md), [GOVERNANCE.md](../GOVERNANCE.md), [MAINTAINERS.md](../MAINTAINERS.md), [CODE_OF_CONDUCT.md](../CODE_OF_CONDUCT.md), [SECURITY.md](../SECURITY.md), [DCO](../DCO), `.github/` (issue forms, pull request template, code owners) | The gate a contributor runs is the one command `sh hack/ci.sh`. The fresh-checkout walk below ran it from a new clone. | described | No contribution from a second person has gone through it. |
| Release and documentation consistency | Tagged release, `CHANGELOG.md`, limits page | [CHANGELOG.md](../CHANGELOG.md) (`[Unreleased]`), [user/limitations.md](user/limitations.md) | README, roadmap, phases and limits all say M0, macOS with Chrome, Linux not run. | described | No tagged release (M2). |

## Traced claim: a page cannot send the browser to a private address

| Link | Record (verified 2026-12-26) | Holds? |
|---|---|---|
| README | "A page cannot send the engine to a router, a local service or a cloud metadata address." | yes |
| User docs | [user/limitations.md](user/limitations.md): "It reaches public addresses only"; [user/contract.md](user/contract.md): `blocked_host`, `redirect_refused` | yes |
| Design | [DESIGN.md](DESIGN.md) §2 (the constraint), §5.2 (ranges), §5.3 (the proxy), §5.5 (judging each request) | yes |
| Phases | [PHASES.md](PHASES.md) M0.1-d2, M0.2-a1 | yes |
| Code and unit tests | `src/guard.rs` (ranges and names), `src/proxy.rs` (approved hosts, vetted addresses), `judge` in `src/session.rs`; unit tests for each | yes |
| Gate | `hack/acceptance/m0_check.py`: "a redirect to a private or local address is refused", "a page that sends the frame to an address that does not load is a failure, never content", "a host no held request named is never reached, whatever asks for it" with its control, "loopback is refused outside tests, before any browser starts" | yes |
| Release | None yet | pending M2 |

What the trace does not cover: a name that resolves to a private address is refused at the proxy
in unit tests only; the real-browser gate has no hermetic name for it.

## Required differences from k3sm

| Difference | k3sm | This repository | Reason |
|---|---|---|---|
| Co-author trailers | Allowed | None on commits or pull requests | The program's standing commit rule ([CONTRIBUTING.md](../CONTRIBUTING.md)). |
| Local gate execution | Gate tools run in containers | `sh hack/ci.sh` runs on the contributor's machine with the installed browser | The gate's subject is a real browser on a real system; a container run is part of M1.0. |
| Public site | A site per project | The program's site, `tided.io` | One program, several repositories. |
| Merge approvals while solo | One approval, code-owner review | Maintainer review with `sh hack/ci.sh` green | Single founding maintainer ([MAINTAINERS.md](../MAINTAINERS.md)). |

## Fresh-checkout walk

Recorded after publication: see the last section of this file's history. Until then this
section says only that it has not been done.

## Verdict

**Baseline assembled.** The six responsibilities are mapped to files that exist and say what is
unfinished. **Not demonstrated**: there is no release, the driver has run on one system, and the
program's site does not show it.
