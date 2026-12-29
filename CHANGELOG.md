# Changelog

All notable changes to `tided-browser` are documented in this file.
This repository follows Conventional Commits and authoritative milestone tracking in `docs/PHASES.md`.

## [Unreleased]

### Changed
- **The wait after a page loads:** the driver counts the one-shot timers a page sets while it starts (a delay of 0.5 s to 5 s, and one timer down a chain) and reads the page when they have run and what they asked for has been answered. A page that loads its body from a timer is read with the body, with no wait named; before, the driver answered such a page after 0.5 s of quiet network without it. With no wait named the limits are 3 s for a page that does not go quiet and 10 s for one that has put work off with a timer; `render_wait_ms` is one limit for both. The count is a script the driver runs in the page, in plain sight at `window.tidedTimers`. A page whose timers bring nothing is read later than it was: `docs/user/limitations.md` has the measurements.
- **The trace:** `waited_ms` says how long the wait after the load event was, and `deferred` (`done`, `unfinished`) with `deferred_ms` says what became of the work a page had put off with a timer. A fetch that failed after the browser started keeps what the run saw in its trace. The schema is still `tided.browser-trace/v1`; no field was removed or renamed.

### Fixed
- **A selector that never appears:** with `wait_selector` set and nothing matching when the wait ends, the driver answers `failed_retryable` / `timeout` with the selector and the time waited, and no page. Before, it answered the page as read and said `missing` only in the trace, so a keeper reported `fetched`. A selector the browser does not take is `failed_config` / `invalid_request`, before the site is asked for anything.

### Added
- **`tided-driver-browser` (M0):** a fetch driver for the TIDED keeper that reads one page with a Chromium-family browser and answers on the `fetch-worker` contract. Shapes `page` (text with headings, lists and tables), `raw` (the rendered HTML) and `json`; `capture = "package"` adds the rendered HTML, the links, the accessibility outline and the JSON the page loaded, under a manifest in the keeper's `tided.capture-package/v1` schema.
- **A guard the driver holds:** the browser's only route is a SOCKS5 proxy the driver runs for the one fetch. The proxy connects to a host only when a held request of the page named it, and to an address only when it is public. Private, local, link-local and reserved addresses are refused for the page and for everything it loads; loopback is allowed only under `TIDED_ALLOW_LOOPBACK=1`.
- **The site's own answer:** the status and the address reported are those of the document committed in the top frame, taken only from a server's answer for it. A 4xx or 5xx comes back as that status with no content, with `Retry-After` as `retry_after_s`. A page that sends its frame to an address that does not load is answered as that failure, never as the engine's error page.
- **One client on every path:** the browser is started with the keeper's user agent, `TIDED/0.1 (+https://tided.io/bot)`, so the document request, the requests a page makes and `navigator.userAgent` name the client the keeper read `robots.txt` for. The first build sent the engine's own (`HeadlessChrome/…`).
- **Typed failures:** `invalid_request`, `blocked_host`, `no_browser`, `too_large`, `redirect_refused`, `content_type_mismatch`, `tls_failure`, `dns_failure`, `connection_failed`, `timeout`, `render_failed`, each with the keeper's outcome class.
- **A supervisor:** the browser runs under a second copy of the driver that ends it and removes its profile when the driver ends for any reason, a kill included.
- **A run trace:** one `tided.browser-trace/v1` line on standard error with the browser version, how the page settled, which reader produced the text, and every connection the browser asked for.
- **Gates:** `hack/acceptance/m0.sh` (38 cases with a real browser on a loopback site) and `hack/acceptance/m0_keeper.sh` (the same driver under a TIDED keeper), run by `sh hack/ci.sh`.
- **README modules:** the README's header, navigation, cards, section banners, flow diagram, table and callout are self-hosted SVG modules in `brand/readme/`, rendered from `brand/readme/spec.json` with markframe. Its sentences, commands and links stay plain Markdown.
- **A review record:** `docs/design/m0-review.md` holds the independent review of the first build (one blocker, five major and two minor findings), the change made for each, and the unit test or gate case that holds it.
