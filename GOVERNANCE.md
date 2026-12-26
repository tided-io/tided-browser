# Governance

> **Status: bootstrapping.** `tided-browser` is part of the TIDED program and has a single
> founding maintainer. This document records the governance model the project is growing into;
> multi-maintainer voting thresholds become operative as maintainers are added.
> [MAINTAINERS.md](MAINTAINERS.md) reflects the current maintainer list.

## Roles

- **Contributor** — anyone who submits code, documentation, issues or reviews. Every commit
  carries a [DCO](DCO) `Signed-off-by:` trailer.
- **Reviewer** — a contributor who reviews pull requests. Reviews are advisory until a
  maintainer merges.
- **Maintainer** — holds merge and release authority, listed in [MAINTAINERS.md](MAINTAINERS.md).

## Decision making

- **Routine changes** land by focused pull requests with `sh hack/ci.sh` green locally and
  maintainer review before merge.
- **Changes to what the driver reaches, returns or refuses** update
  [docs/DESIGN.md](docs/DESIGN.md) or add a note under `docs/design/` in the same pull request.
- **The driver contract** is owned by [`tided-io/tided`](https://github.com/tided-io/tided). A
  change to it is decided there first; this repository follows.
- **Governance changes** require maintainer approval (and a two-thirds supermajority once
  several maintainers exist).

## Code of Conduct

All participation is governed by [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).
