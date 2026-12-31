# `tided-browser` design

`tided-browser` holds the browser driver of the TIDED program: one program,
`tided-driver-browser`, that reads one web page with a browser engine and answers with the text,
the structure and the data of that page. It is for people who run
[TIDED](https://github.com/tided-io/tided) and need pages a plain HTTP request does not answer,
and for people who review how TIDED reaches the web.

Design state: version 0.4, 2026-12-29. Version 0.3 followed the independent review recorded in
§3; version 0.4 changes the wait after a page has loaded, what a selector that never appears
answers, and how far a page that sends its frame on is followed (§3, F11 to F22; §5.5). Sections
4 and 5 describe the code at M0 and are checked by the gates in §9. Every measurement was taken
on the machine named in §9. Statements about engines other than Chrome are proposals until the
bench of M1 has run, and are marked as such. Claims are labelled verified (with the command),
reported (with the source) or inferred (with the basis).

## 1. Context

TIDED keeps web sources current and serves bounded reads of them to agents. Its keeper fetches
over HTTP. When a page needs an engine, the keeper starts a fetch driver: a separate program
that takes one JSON request on standard input and gives one JSON answer on standard output
([pluggable-drivers.md](https://github.com/tided-io/tided/blob/main/docs/design/pluggable-drivers.md)).
The keeper types what it gets back, and a page whose HTML is an empty shell for a script comes
out as `incomplete` with the reason `thin_spa_shell` and a browser driver as the next step
([typed-fetch-results.md](https://github.com/tided-io/tided/blob/main/docs/design/typed-fetch-results.md)).

Two browser drivers exist in [`tided-plugins`](https://github.com/tided-io/tided-plugins):
`tided-driver-cdp` and `tided-driver-playwright`. They return what a person's browser shows, as
page text or a screenshot. An agent reading a page wants three other things from the same engine:

- the text, bounded, with headings, lists and tables kept and navigation chrome left out;
- the structure a person would act on, small enough to read whole;
- the data the page loaded. A page built by script usually fetches JSON and draws it; the JSON is
  the fact and the drawn page is a copy of it.

A browser is also the widest door in the system. A page chooses what the engine requests, and an
engine left to itself will reach a router's admin page or a cloud metadata address as readily as
a public site. The existing drivers lean on a list of blocked destinations inside the engine.

Smaller engines aimed at automated reading are appearing
([Servo](https://servo.org/), [Lightpanda](https://lightpanda.io/); reported from the project
pages, December 2026). M0 measures none of them.

Target outcome: one driver that owns what is returned and what is reached, with the engine
behind it chosen by measurement and replaceable without changing what TIDED stores.

Boundaries. This repository writes no engine. The driver reads one address per run, follows no
links, fills no forms, keeps no session between runs, and adds no way around a refusal: it
names itself as TIDED on every request (§5.4), disguises nothing about the browser, solves no
challenge and retries nothing.

## 2. Core constraint

**The browser reaches the network only through the driver, and the answer is the driver's own.**

Consequences:

- Every connection the browser makes goes through a proxy the driver runs for that one fetch.
  The proxy connects to a host only when the driver approved it, and to an address only when the
  address guard allows it (§5.2, §5.3). The browser has no other route: no direct connections,
  no name lookups of its own, no debugging port.
- Everything a caller depends on (the files, the status, the refusals) is produced by the driver
  from the Chrome DevTools Protocol (CDP), the one interface the candidate engines share. The
  domains used are `Target`, `Page`, `Network`, `Fetch`, `Runtime` and `Browser`, with
  `Accessibility` as an extra whose absence removes one file from a package.
- The driver is a guest of the keeper's rules. The keeper has already read `robots.txt` for the
  address and paced the origin before it starts any driver
  ([DR-011](https://github.com/tided-io/tided/blob/main/docs/decisions/DR-011-keeper-driver-gate-and-robots-opt-out.md)).
  The driver loads that one document, a second time only for the reasons in §5.5, and reports the
  HTTP status the engine was given. A 403 is a 403 in the answer.
- One fetch is one browser, one throwaway profile and one answer. Nothing a page stored is there
  for the next page.

## 3. Review findings and revisions

Findings from building M0 against Chrome 159 (verified on the machine in §9, 2026-12-26; each
names the check that shows it). They are the reason the design differs from its first draft.

| # | Assumption | What was measured | Revision |
|---|---|---|---|
| F1 | Start-up flags keep the browser from making connections of its own. | For a page of one request the proxy was asked for 12 connections, 11 of them the browser's own: `www.google.com:443` (8), `accounts.google.com:443`, `clients2.google.com:80`, `www.gstatic.com:443`. Flags in force included `--disable-background-networking`, `--disable-component-update` and `--disable-sync`. (Run trace of 3 fetches of `/static.html`.) | The proxy connects only to approved hosts: the requested host, and the host of each page request the driver let through. The 11 are refused as `unrequested`. |
| F2 | A browser that exits when its debugging pipe closes is all the clean-up a killed driver needs. | Chrome 159 does exit: within 0.2 s of the pipe closing, and all 10 of its processes were gone 0.25 s after `kill -9` of the process holding the pipe (3 runs each). The profile directory was still on disk every time. The first build of the driver also left 7 browser processes after a `kill -9`; the cause was not isolated. (A harness holding the two pipes; gate, first run.) | A supervisor process owns the browser's life (§5.4): it ends the browser's process group and removes the profile, and rests on nothing the engine does by itself. The gate's clean-up cases pass: a signal, a kill, a group kill, and a driver gone before the supervisor's first line. |
| F3 | Only the page's own requests can be held. | Requests of a dedicated worker pause at the page session's `Fetch` domain like the page's own. A service worker's script fetch, a WebSocket handshake and a `preconnect` hint do not pause there. (Gate cases "a worker's requests are held like the page's own" and "a host no held request named is never reached".) | Held requests approve their host. Traffic that is never held reaches approved hosts only; to any other host it is refused at the proxy. |
| F4 | Approving a WebSocket's host when the browser reports the socket would cover that case. | The browser starts to connect before the event is read, so the first attempt races the approval. (Observed while writing the gate.) | Removed. A host is approved by a held request and by nothing else, so the outcome is the same on every run. |
| F5 | The status of a page is the status of its first response. | A page that moves the frame by script to a missing address ends on a 404 document. (Gate case "a page that sends the frame elsewhere is read where it ends".) | The status reported is that of the document committed in the top frame when the page settles. |
| F6 | A redirect is one request. | Each hop of a redirect pauses at `Fetch` again with its new address. (Gate case "a redirect to a private or local address is refused".) | Each hop is judged like a first request, so a public page cannot send the engine to a private address. |
| F7 | The engine reports a document's type as the server sent it. | An RSS document served as `application/xml` is reported as `application/rss+xml`. (Gate case "a document that is not HTML is read as the server sent it".) | The answer carries the engine's type for a document that is not HTML; callers match on the family. |
| F8 | A request that is held is the first the network hears of an address. | When a page sends the frame to another address, the engine asks the proxy for a connection to it before the request is held. (Gate case "a page that sends the frame to an address that does not load is a failure, never content": the proxy's record for `10.255.255.1` is `unrequested`.) | Nothing changed: the proxy refuses a host no held request approved, which is the rule of F3. |
| F9 | The engine lays out any tree a script builds. | Through the driver a tree of 1,500 nested elements is read and one of 1,800 crashes the page. Chrome alone, with no reader, does not finish a tree of 2,000. (A loopback page that nests `div` elements.) | The reader walks 1,000 levels and says the text was cut (§5.5). A page the engine cannot lay out is `render_failed`. |
| F10 | A browser fetch is the keeper's client. | The first build sent the engine's own user agent. A loopback page that echoes the header saw `HeadlessChrome/159.0.0.0` on the document request, on a scripted request and in `navigator.userAgent`, while the keeper's `robots.txt` check before the driver starts is made as `TIDED`. (Measured 2026-12-26.) | The browser is started with the keeper's user agent, `TIDED/0.1 (+https://tided.io/bot)` (§5.4), so a site sees one client on every path. (Gate case "every request a site saw named TIDED as the client".) |

Timing (verified, 7 runs per page, release build, loopback site): one fetch takes 0.96 s at the
median for a static page and for a page built by script, 0.5 s of which is the quiet period.

What the guard rests on in the engine (reported from Chromium's documentation, read 2026-12-26):

- With a SOCKS5 proxy the engine hands the name to the proxy: "name resolution is always done
  proxy side" ([proxy.md](https://chromium.googlesource.com/chromium/src/+/HEAD/net/docs/proxy.md)).
  That is what lets the driver's proxy vet every address.
- Loopback and link-local addresses bypass a proxy by default, and the bypass rule `<-loopback>`
  "subtracts the implicit proxy bypass rules" (same page). The driver sets it.
- A single configured proxy has no direct fallback: when it is unreachable "all requests would
  fail with `ERR_PROXY_CONNECTION_FAILED`" (same page).
- `--host-resolver-rules="MAP * ~NOTFOUND , EXCLUDE <proxy>"` is "a catch-all to prevent Chrome
  from sending any DNS requests over the network"
  ([SOCKS proxy notes](https://www.chromium.org/developers/design-documents/network-stack/socks-proxy/)).
- `--remote-debugging-pipe` "enables remote debug over stdio pipes [in=3, out=4]"
  ([content_switches.cc](https://chromium.googlesource.com/chromium/src/+/HEAD/content/public/common/content_switches.cc)).

Findings of the independent review (2026-12-26, before the first publication). The reviewer had
not written the code and was given none of the author's conclusions.
[design/m0-review.md](design/m0-review.md) has the reproduction and the check for each.

| # | Severity | What the first build did | Revision |
|---|---|---|---|
| R1 | Blocker | Answered the engine's own error page as the page, with status 200, when a page sent its frame to an address that did not load. | The status comes only from a server's answer for the document the frame shows; a document without one is a failure (§5.5). |
| R2 | Major | Wrote the indented form of a JSON document after applying the byte limit: 60,003 bytes became 150,008 under a limit of 65,536. | The indented form is held to the limit and given up when it passes it (§5.6). |
| R3 | Major | Returned no text for a page that is one block longer than the limit. | The part that fits is kept. |
| R4 | Major | Read table cells and preformatted text with the engine's layout text, past the reader's own rules. | Both go through the reader's walk; a row that lays the page out is read as the blocks it holds (§5.5). |
| R5 | Major | Copied a node's name once per child while building the outline: about 1 GiB for a 1 MiB name over 1,000 children. | The name is shared. |
| R6 | Major | Left the profile behind when the driver was gone before the supervisor's first line was read. | A failed write is read as the driver being gone (§5.4). |
| R7 | Minor | Let through ten IPv6 forms outside public space. | An IPv6 address passes only inside `2000::/3` (§5.2). |
| R8 | Minor | Could end without an answer when standard error was closed. | The trace is written so that it cannot fail the run. |

The review also corrected F2, which in version 0.2 said the engine does not exit when its pipe
closes.

Findings from reading pages that put their content off, and pages that send their frame on
(verified on the machine in §9, 2026-12-27 to 2026-12-29; §9 has the commands).

| # | Assumption | What was measured | Revision |
|---|---|---|---|
| F11 | A page whose network has been quiet for 500 ms has shown what it has. | A page shows a heading and sets a timer for 4.2 s, and the timer's callback asks for the body. The driver answered after 1.02 s at the median with the heading alone, and the site was never asked for the body (5 runs). Naming a wait of 8 s changed nothing (1.00 s, 2 runs): the wait is a limit, and the quiet network ended it after 0.5 s. | The driver counts the one-shot timers a page sets while it starts, and a page with one still to run is not quiet (§5.5). Gate case "a page that loads its body from a timer is read with the body, with no wait named". |
| F12 | A request ends when its answer has arrived. | The engine reports no end for a `fetch` whose body the page does not read. A page that makes one such request never went quiet and was read when the wait ran out, 3.03 s after it loaded. The same page was quiet after 0.54 s when it read the body, after 0.55 s when the answer was empty, and after 0.53 s when it asked with `XMLHttpRequest` (one run each, the `waited_ms` of the trace). | A request that a timer started is waited for until it is answered, not until it ends (§5.5). The rule for quiet is as it was: a page with such a request is read when the wait runs out. |
| F13 | A selector that was not found is a note for the trace. | With `wait_selector: "#never"` the driver answered the page as read after 3.5 s, with `missing` in a trace the keeper does not read, and keeper `v0.1.0-rc.2` reported the fetch as `fetched` with `done` as the next step (a one-shot fetch of a loopback page). The caller had said what makes the page ready, and was handed a page that was not. | A selector that is still missing when the wait ends is a failure, `timeout`; one the engine does not take is `invalid_request` (§5.1, §5.5). Gate case "a selector that never appears is a timeout, never a page"; the keeper gate checks what the keeper reports. |
| F14 | A page that sends its frame on comes to an end. | A page that loads itself again 0.05 s after it was loaded was asked for 1,315 times and never read: the fetch ended as `timeout` after 78 s. One that goes to a new address each time was asked for 14,836 times in as long. Waiting for a page's timers (F11) added a third kind: a page that loads itself again after 1.5 s was asked for once before, and twice with the wait. | The driver follows five moves of a page in one fetch, and none to an address that was loaded twice. It waits for the timers of one document, and loads a page that was held for its timers only again when it has a reason (§5.5). The three pages are now asked for 2, 6 and 1 times. Gate cases "a page that goes on loading itself again is loaded twice at most, and read" and "a page that keeps sending its frame on is a failure, never content". |
| F15 | A page that has gone quiet stays where it is while it is read. | A page that loads itself again 0.53 to 0.59 s after its load event was read in 9 of 14 fetches. The other 5 failed as `render_failed`: the frame had gone to another document while the first was read. | Once the wait is over the driver follows no move, so the frame keeps the document that is read (§5.5). The same page was then read in 14 of 14 fetches. |
| F16 | A page that is not let load itself again stays as it was. | The engine leaves off reading a document at the script that sends its frame on. With that load given up the frame shows the part before the script, and no load event comes. | A page that asks for its third load before it has been parsed is a failure and never content; one that has been parsed is read as it stands (§5.5). Gate case "a page that keeps sending its frame on is a failure, never content". |
| F17 | A question the driver puts to a page is answered by that page. | The engine keeps a question to a page that is on its way to another document, and the next document answers it. The look that closed the count of one page's timers closed the count of the next, and the text that page brought from a timer was missing (moves 505, 515 and 525 ms after the load event, one fetch each). | A page on its way is asked nothing, a question of the wait is given up after 1 s, and the look that closes a count names its document (§5.5). Gate case "a page that sends the frame elsewhere is read where it ends". |
| F18 | Going back to a page is a move like any other. | The engine keeps a page as it is left. When a script goes back to it, it is shown again with no request and no load event, and the driver answered `timeout` after 30 s. | The engine is started without that store (§5.4). The same gate case. |
| F19 | The driver is told of the end of every request it was told of. | Not of the one for a worker's script, nor of one that is open as the page goes on to another, such as the one for its icon. A page that started a worker from a timer was held for the whole 10 s. One reached from a page with an open request was read when its 3 s were over, and not once it was quiet. | The first is no work of a timer: a page with a worker is read when its 3 s are over, or 2 s after the timer that started the worker ran when that is later. The second is forgotten as the page is left (§5.5). Gate cases "the text a worker brings is read" and "a page that sends the frame elsewhere is read where it ends". |
| F20 | A page starts its work once, by its first load event. | A page that loads the page proper and writes it over itself has a second load event. What the page proper asked for came 3.5 s after the first, and the driver had read the page at 3 s without it. | The wait starts again at such an event, within bounds (§5.5). Gate case "a page that writes the page proper over itself is read once that is done". |
| F21 | The site is asked for what the trace counts. | Two addresses a page named to be loaded ahead of a visit (speculation rules) were loaded with no request held or reported: the site saw 4 requests and the trace had 2. And the engine lets go of the requests it holds for a page as that closes: a page that asked for itself without pause was asked for once more than the trace had in 8 of 28 fetches. | The profile turns such loads off, and the browser is ended without closing the page (§5.4). The numbers then agreed in 28 of 28 fetches of the second page. What a service worker asks for is still not in the trace's count, since it is not held (F3). Gate cases "a page loads nothing ahead of a visit" and "the browser is ended and not asked to close"; a unit test holds that a page which was read is not closed either. |
| F22 | A request that is held is one the page still wants, and the document the frame shows made it. | The engine can hold a request when the page has given it up for its next, and one that a page made as it was being left when the next document is there. A page that changed its cookies and asked for itself every millisecond until it was left ended as `redirect_refused` in 7 of 20 fetches: its last request was held as the second document had just come, and was taken for a third load that this one asked for. | The driver keeps each request for a document by its id. One that is over when it is held is no move. One of the page before does not end the fetch when it asks for the address the frame shows, and an address counts as loaded when its document is shown (§5.5). The same page was read in 20 of 20 fetches, with 2 requests to the site in each, as before. Gate case "a page that goes on loading itself again is loaded twice at most, and read"; unit tests hold the rule for a request that is over. |
| F23 | A page that has a reason to be loaded again comes to that load. | The engine can give up the load a page began for the next one a script of it asks for. A page that asked for itself at the end of 100 ms of work each time, from 1.5 s on, was on its way again whenever it had answered why. No load was ordered, it was asked once more, and the fetch ended as `timeout` after 78 s. | The engine does not treat a load like that when it was ordered over the debugging pipe. It gives up what the page asks for until that load begins, and heeds none of its scripts from then on until the document is about to be shown. So the driver orders the load, and gives up what the page asks for itself meanwhile. The same page was read after its second load in 20 of 20 fetches, with 2 requests to the site in each. The same gate case. |
| F24 | What goes on without end is the top frame. | A page with a frame that loads itself again as soon as it is there was read after 30.7 s, and the site was asked for that frame about 10,000 times (two fetches, 2026-12-31): the load event of the page waits for its frames. With the frame on another site the page was read after 3.8 s, with 966 requests for the frame. | A frame in the page is held to the numbers of the top frame (§5.5). The first page asks for its frame twice now and is read after 1.3 s. The engine gives a frame from another site a process of its own, and the session of the page does not see what it asks for after its first document: that is an open limit. Gate case "a frame in the page that goes on loading itself again is loaded twice at most". |

## 4. Architecture

```
            one JSON request                                   one JSON answer
keeper ───────────────────────▶ tided-driver-browser ───────────────────────▶ keeper
                                  │
                                  ├─ guard       which addresses may be reached
                                  ├─ proxy       SOCKS5 on loopback: approved hosts, allowed addresses
                                  ├─ supervisor  the same binary; ends the browser when the driver is gone
                                  │     └─ browser   headless, own profile, own process group
                                  │           ▲ CDP on two pipes      │ every connection
                                  ├─ session ─┘                       ▼
                                  │    holds each request, judges it, approves its host ──▶ proxy ──▶ site
                                  └─ shape       the files, within the byte limit
```

One fetch, in order:

1. The driver reads the request and refuses what it does not offer (§5.1).
2. The guard checks the requested address. A private address ends here, before a browser starts.
3. The proxy starts on a loopback port and the requested host is approved.
4. The supervisor starts the browser with a new profile, the proxy as its only route, and CDP on
   two pipes.
5. The session holds every request of the page. Each is let through (its host is approved
   first), skipped (images, media, fonts) or refused (anything the guard refuses).
6. The session waits for the load event, then for the page to be quiet: its network, and the
   timers it set while it started (§5.5). It checks that a server answered for the document the
   frame shows, then reads the page in an isolated world.
7. The driver closes the browser and checks the proxy's record: a page counts as read only when
   the proxy connected to the requested host for it.
8. Shape builds the files within the byte limit, and the driver writes the answer.
9. A one-line trace of the run goes to standard error.

| Responsibility | Component |
|---|---|
| Request and answer types | `src/contract.rs` |
| Address policy | `src/guard.rs` |
| The only route out of the browser | `src/proxy.rs` |
| Finding, starting and ending the browser | `src/browser.rs` |
| CDP messages | `src/cdp.rs` |
| One navigation: hold, judge, settle, read | `src/session.rs`, `src/timers.js`, `src/extract.js` |
| Files and byte limits | `src/shape.rs` |
| Validation, typed failures, deadline, signals, the one answer | `src/main.rs` |

## 5. Subsystem designs

### 5.1 The contract

The request and the answer are the keeper's `fetch-worker` contract; the reference for this
driver's use of it is [docs/user/contract.md](user/contract.md).

Read from the request: `source`, `shape` (`page`, `raw`, `json`), `max_bytes` (8 MiB when
absent), `render_wait_ms` (the one limit of the wait after load, at most 60 s; when it is absent
the limits are those of §5.5),
`wait_selector` (or `TIDED_WAIT_SELECTOR`), `capture` (`snapshot`, `package`), `keep_raw`,
`browser_path`, `driver`. Fields that have no meaning for one rendered page are passed over.

Refused with `failed_config` / `invalid_request`, because passing them over would change what
the caller gets: any other shape, the `screenshot` capture, any tool, any parser, a reader, a
precheck, request headers of the caller's, a redirect host list, a negative wait.

The answer is success (files, `final_url`, `content_type`, `title`, `raw_bytes`, `status`) or one
failure:

| What happened | `outcome` | `reason` |
|---|---|---|
| The site answered 400 to 599 | left to the keeper, which classes `status` | |
| The request is one the driver does not offer | `failed_config` | `invalid_request` |
| The selector to wait for is not one the engine takes | `failed_config` | `invalid_request` |
| The requested address is private or local | `failed_config` | `blocked_host` |
| No browser on the machine | `failed_config` | `no_browser` |
| The page is larger than `max_bytes` in a shape that cannot be cut | `failed_config` | `too_large` |
| The page sent the frame to an address that is not read | `failed_permanent` | `redirect_refused` |
| The page sent the frame on more often than the driver follows | `failed_permanent` | `redirect_refused` |
| The address serves something that is not text | `failed_permanent` | `content_type_mismatch` |
| The certificate or the TLS handshake failed | `failed_permanent` | `tls_failure` |
| The name has no address | `failed_retryable` | `dns_failure` |
| Nothing answered at the address | `failed_retryable` | `connection_failed` |
| The time for the fetch ran out | `failed_retryable` | `timeout` |
| A selector that was waited for is not in the page when the wait ends | `failed_retryable` | `timeout` |
| The browser failed or the page could not be read | `failed_retryable` | `render_failed` |

A failure carries no files. The engine's error identifiers (`net::ERR_…`) are mapped to these
reasons by a closed table in `src/main.rs`; one that is not in the table is `unclassified`.

The trace on standard error is one JSON line, `tided.browser-trace/v1`: the browser's version,
how the wait ended and how long it was, what became of the work the page had put off with a
timer, which reader produced the text, counts of requests let through, skipped
and refused, and the proxy's record of each connection asked for. A fetch that failed after the browser
started keeps what the run saw in its trace. The keeper reads standard error only when a driver crashes,
so the trace is for the person running the driver by hand and for the gate. Facts that change
from run to run stay there and out of the stored files.

### 5.2 Guard

An address may be reached when it is public. In IPv4, refused: private ranges (10/8,
172.16/12, 192.168/16), carrier-grade NAT (100.64/10), link-local (169.254/16, which holds the
cloud metadata address), the unspecified and reserved ranges, documentation and benchmarking
ranges, multicast.

In IPv6 the rule is stated the other way round, because public addresses are handed out of one
range: an address passes when it lies in `2000::/3` and outside what is set aside within it
(`2001::/23` for protocols, which holds Teredo, benchmarking and ORCHID; the documentation
ranges `2001:db8::/32` and `3fff::/20`). Everything else is refused: unique-local, link-local,
site-local, multicast, the unspecified address, and space nobody has been given. An address
that carries an IPv4 address (mapped, the NAT64 well-known prefix, 6to4) is judged by its IPv4
part.

Loopback is allowed only under `TIDED_ALLOW_LOOPBACK=1`, the keeper's switch for tests.

Names that only a local network can answer are refused before any lookup: `localhost` (outside
tests), names ending in `.internal`, `.local`, `.localdomain`, `.home.arpa` or `.lan`, and names
of one label. A name is resolved by the driver, and a name with one refused address is refused
whole. An address must be `http` or `https`, with a host and with no user name or password.

### 5.3 Proxy

A SOCKS5 server on a loopback port chosen by the system, alive for one fetch. It accepts
`CONNECT` only. For each request it checks, in order: the host is approved; the guard allows
every address the name resolves to; a connection to one of those addresses succeeds. It then
relays bytes. It connects to the address it vetted, so a name cannot answer differently between
the check and the connection.

Each request leaves a record with one of six outcomes: `connected`, `unrequested` (the host was
not approved), `blocked` (the guard refused it), `no_address`, `unreachable`, `unsupported`.
The driver reads the record twice: to say why a navigation failed, and to confirm at the end
that the requested host was reached through the proxy. A page for which the proxy has no
`connected` record for the requested host is answered as a failure, which is the check that the
engine honoured its proxy settings on this run.

### 5.4 Browser and supervisor

The browser is found by the request's `browser_path`, then `TIDED_BROWSER`, then the usual
install paths and names of Chrome, Chromium, Edge and Brave. `TIDED_BROWSER=none` means there is
none.

It is started headless with a profile directory made for the fetch (mode 0700, under the
scratch directory the keeper gives the driver, `HOME` pointing into it), the proxy as its only
route (`--proxy-server`, `--proxy-bypass-list=<-loopback>`, a host resolver rule that answers
every name but the proxy's as not found), QUIC off, WebRTC limited to proxied routes, images off,
no pages kept to go back to (`--disable-back-forward-cache`, F18), and CDP on file descriptors 3
and 4 (`--remote-debugging-pipe`). No debugging port is opened. The profile comes with one
setting: the engine loads nothing ahead of a visit, whatever a page names for that (F21).
The engine's own sandbox stays on: the driver never passes `--no-sandbox`.

It is started with the keeper's user agent, `TIDED/0.1 (+https://tided.io/bot)` (`--user-agent`). The
document request, the requests a page makes and `navigator.userAgent` carry it, so a site sees
the client the keeper read `robots.txt` for, and a refusal it gives that client is the answer
(F10).

The driver starts the browser through a supervisor: the same binary run as
`tided-driver-browser --supervise`. The supervisor puts the browser in its own process group
and waits for one of two things: the browser exits, or the supervisor's standard input closes.
Only the driver holds the other end of that pipe, so it closes when the driver ends for any
reason, a `kill -9` included. Either way the supervisor ends the browser's process group and
removes the profile. When the driver is gone before it has read the supervisor's first line,
the supervisor does the same at once. The driver also ends the browser itself on every path it
controls: the normal one, a signal (`SIGINT`, `SIGTERM`, `SIGHUP`), and its own deadline. It asks
the browser to close neither the page nor itself before that: the engine would let go of the
requests it holds, and the site would get them (F21).

Chrome exits by itself when its pipe closes (F2). The supervisor is there for what that leaves:
the profile on disk, child processes of an engine that is slower to notice, and an engine that
does not exit at all.

The deadline is 75 s plus the wait the request names. The keeper ends a driver at 90 s plus
that wait, so the driver's typed `timeout` answer comes first. (Verified with keeper
`v0.1.0-rc.2` and a stand-in driver that never answers: the keeper ended it after 90.3 s with no
wait named, and after 98.3 s with a wait of 8 s.) The longer limit a page's timers can bring
(§5.5) adds nothing to the deadline. A request that names no wait has the keeper's 90 s whatever
the page does, so there is no room to add, and none is needed: 30 s to load and 13 s of wait at
most (§5.5) leave the reading its time inside the 78 s. A page that sends its frame on has the
longer limit for one of its documents; a line of documents that are slow to load can still come to
more than the 78 s, and ends as `timeout`. For a page that keeps its scripts busy, the first
navigation has 30 s and each command after it 20 s at most. One that was busy from its load on
ended as `render_failed` after 62.4 s, and as `timeout` after 23.4 s when an element was waited for
(loopback pages, one run each).

### 5.5 Session

One navigation in a new browser context. Downloads are denied and a dialog is dismissed as it
opens.

Every request pauses at `Fetch.requestPaused` and is judged:

- `http` and `https` to an address the guard allows: the host is approved at the proxy, then the
  request continues.
- Images, media and fonts: failed in the browser as blocked by the client. A model reads none of
  them and they are most of a page's bytes.
- `data:`, `blob:` and `about:` never leave the browser and continue.
- Anything else, and any address the guard refuses: failed as unreachable. When the refused
  request is the top frame's document, the fetch ends as `redirect_refused`.

**A page that sends its frame on.** By script, by a refresh or by a form, a page can go to
another address, and it is read where it ends. A move to an `http` or `https` address, one back
to an earlier page included, is a request for a document of the top frame and is held like any
other request. The driver follows five of them in one fetch, as many as the keeper follows
redirects, and none to an address that was loaded twice. A document that is on its way counts as
loaded. The second load is for the page that sets a cookie and loads itself again; a third would
be one of many (F14).

The hops of a redirect are judged by the guard. They are no moves of the page and none is
stopped for the count: the engine bounds them itself. The addresses they lead to count as
loaded, each once for the move. A form that is posted is one of the five moves and no load of
its address, because what it brings is not the page it was sent from. A move that brings no
document, such as a download, or one the page takes back for its next, leaves the page what it was
and its address not loaded. A document the page made up (`blob:`), or that its own service worker
answers with, comes with no request that is held, and only those are counted. A page that goes from
one to the next ends as `timeout` when the time for the fetch is over. What its service worker asks
the site for meanwhile is not held either (F3).

A frame inside the page gets an address twice as well, and six documents in all (F24). Its
redirects count among the six, because what it shows is not read. After that it stays as it is.

A move that is not followed is failed as given up, and the engine then leaves the frame on the
document it shows. What giving up means depends on where the page wanted to go:

- To the address the frame shows, when the page has been parsed to its end (`DOMContentLoaded`).
  The page only loads itself again, so it is read as it stands. When it has not loaded yet no load
  event follows, and its wait starts there. The address is the one in the address bar, where a
  script may have put another in place of the document's own (`pushState`). The answer to a posted
  form is not taken for the page at its address: loading it again would post the form again.
- To the address the frame shows, before that. What is there is part of a page (F16). The fetch
  ends as `redirect_refused`.
- To another address. The page is not at its end, and what its last document shows ("please
  wait") is not the page that was asked for. The fetch ends as `redirect_refused`, as a chain of
  redirects does that is too long.

The engine can hold a request late (F22). One that the page has taken back for its next by then is
no move, and the next goes on. One that a page made as it was being left can be held when the
document after it is there. When it asks for the address of that document past the bound, it is
given up, and the document goes on loading: it has asked for nothing. The same goes for one that is
held a moment before, for an address that is on its way: the frame goes on to that.

A script that writes a cookie and asks for its page again before the answer is there takes the
load before back, and the site is asked for another. Each of them is one of the five moves. A page
that goes on like that after it has been parsed is read as it was loaded first.

Once the wait is over no move is followed, so the frame keeps the document that is read (F15).
The trace names each move that was not followed.

After the load event the driver waits for the page to be done, and reads it then. A page that
writes itself anew (`document.open`) has a load event each time. One that comes within `settle` of
the document's first starts the wait again, because what the page wrote starts its work then
(F20). A later one does not, so the wait of such a page ends at most `settle` later than it would
have without.

A page is quiet when no request is in flight, no network event has come for 500 ms, no timer the
driver counts is still to run and none has run in the last 500 ms. What the page before left open
is not in flight. The request for a worker's script stays in flight, because the engine does not
tell of its end: a page with a worker is not quiet, and is read with what the worker has brought
when the wait is over (F19). The wait ends when the page is quiet, or at one of two limits:

| Limit | When no wait is named | It ends the wait of |
|---|---|---|
| `settle` | 3 s | a page that does not go quiet, one with a worker included |
| `deferred` | 10 s | a page that has put work off: a counted timer is still to run, or a request that began as one ran has no answer yet |

A `render_wait_ms` in the request is both limits at once: the one wait the caller asked for.

A `wait_selector` is looked for every 100 ms until the wait ends, and a page is not quiet before
it is found. As the wait ends it is looked for once more. A page whose scripts were busy, or that
was on its way to an address that brought nothing, had not said until then whether it is there. So
this look takes as long as any command may, 20 s for each of its two. When the page has sent its
frame on meanwhile, the wait goes on where it goes.

When the wait ends and nothing matches, the fetch fails as `timeout`, with the selector and the
time waited in the message, and no page is answered: the caller said what makes this page ready,
and it was not there (F13). The class is `failed_retryable`, because an element that was late
once may be there on another try. A page that answered 400 or above is answered with that
status, whether the selector matched or not, and a document that is not text is
`content_type_mismatch`. A selector the engine does not take can never match. The driver tries
it on the empty page the browser starts on, and answers `invalid_request` before the site is
asked for anything, so that the keeper does not try it again. The element is looked for in the
world the page is read in (below), where nothing its scripts do to the functions of the DOM
hides it.

**The timers a page set.** A page that shows a heading and asks for its body four seconds later
has a quiet network in between, and nothing in the network tells it from a page that is done
(F11). The timer does. Before any script of the page runs, the driver puts a script of its own
in the page: `src/timers.js`, with `Page.addScriptToEvaluateOnNewDocument`, in the page's own
world, since that is where a page sets its timers. In the top frame it wraps `setTimeout`,
`clearTimeout` and `clearInterval` and keeps a count, which the driver reads every 100 ms.
Nothing about it is hidden. The count is at `window.tidedTimers` for the page to read, the
wrappers are ordinary functions whose source a page can print, and a timer runs when and as it
would without them.

A one-shot timer is counted when its handler is a function, its delay is from 500 ms to 5 s,
and one of these holds:

- It was set while the page started: before the page's network first went quiet, or in the
  first `settle` of a page whose network never did. The driver closes the count to such timers
  at that moment, and names the document it means (F17).
- The callback of a counted timer set it, one level down at most, and the delays down the chain
  add up to no more than 5 s.

A timer of less than 500 ms runs inside the quiet period that follows whatever set it. One of
more than 5 s is beyond what a read waits for. `setInterval` is never counted.

The bounds are what keeps a page from holding the driver. Of a line of timers that each set the
next, the first two are counted and no more. A loop that sets its next timer from a promise is
outside the callback that started it when it does so, and would count as a first timer every
time round (inferred from how the language runs promise jobs; not measured); closing the count
ends that. The last counted timer therefore runs within 8 s of the load event: set in the first
3 s, with 5 s of delay.

**What a timer started.** A request that begins as a counted timer runs is taken for the
timer's work: one that began after the look before the one that saw the timer had run, or in
the 500 ms that follow. The time is all the driver has to go by, so another request of the
page's that begins then is taken for it too. Such a request is waited for until it is answered.
Its end is not waited for, because the engine reports none for a request whose body the page
does not read (F12). The request for a worker's script is not taken for a timer's work, because
the page is not told of its answer (F19). When that work is done, a page that still does not go
quiet has 2 s more and is then read. That is the 10 s: 8 s for the last timer, 2 s for what it
starts.

The driver begins to look at the load event. A timer that has run by then is not followed up:
what it asked for is waited for like any other request, to `settle` at most.

A page has 1 s to answer a question of the wait: the look at the count, the look for the
selector (1 s for each of its two commands, and longer for the last look), and the one a page is
asked that wants to load itself again. An answer that does not come changes nothing that was
known, so a page too busy to answer is read as it was before there was a count. A document that
answered 400 or above, or that no server answered, is not asked for its count: its answer stands
whatever its scripts would do next.

A page whose frame is on its way to another document is not done, and is asked nothing (F17). The
address has 30 s to answer, as the first one has, and then the fetch ends as `timeout`. A page that
has had its time and asks for itself is on no such way, because that request is given up (below).
One that is open for 0.5 s is not held by the engine: the page's own service worker answers it, and
it is waited for like one to another address. When the next document is there the wait starts again
for it, and a selector is looked for anew. A page that sends its frame on from a timer is therefore
followed like one that does so at once. The timers of the next document are counted as well, unless
a document before it held the wait with its own: a fetch waits for the timers of one document, and
reads the one after it when it is quiet. A page that goes to a new address every two seconds would
otherwise be waited for as often as it does (F14).

**A page that refreshes itself.** The timer that is waited for may do no more than load the page
again, as on a board that shows the latest state. Such a page had gone quiet before its timer
ran, or had had the time a page has to do so, and but for the timer it would have been read. So
it is read as it stands, and the site is not asked for it a second time, unless there is a
reason to:

- the element the caller waits for is not in it;
- it shows no text; or
- its cookies are not what they were before its first script ran. That is how a page that says
  "please wait" tells the server that it may go on.

The page itself is asked for the last two. The engine would keep the question until the next
document is there (F17), so the page's own request is given up first. When there is a reason the
driver orders the load, and that counts against the bounds above like one the page made. What the
page asks for itself meanwhile is given up as well (F23). A page that goes on asking without a
reason is read when its wait is over.

How the wait went is in the trace: how it ended (`quiet`, `settle_time`, `load_timeout`), how
long it was, whether the selector was found, and what became of the work the page had put off
(`done`, `unfinished`).

The price is time on pages whose timers bring nothing a reader wants. §8 names the risk and §9
has the measurements.

Before anything is read, the document the top frame shows must have an answer from a server.
Its status is the status of the fetch and its address is `final_url`; both come from the
engine's record of that answer and never from a script in the page. A frame that shows the
engine's own page for an address that did not load, `about:blank`, or a document a script made
up has no such answer, and the fetch ends as a failure: `redirect_refused` when the address is
one the driver does not read, otherwise the reason the proxy recorded for it. The check runs
again after the read, and a frame that went to another document in between is `render_failed`.

The page is read by a script in an isolated world, so the page's own scripts cannot change what
the reader sees of the DOM API. The names on a page still reach it: a form answers with a control
of its own where a script asks it for a property of that name. So the reader asks the prototypes of
the DOM what a node is and holds. It walks the rendered tree and leaves out scripts and styles,
`nav` and `footer`, form fields, embedded media and frames, and anything hidden. An `aside` is
read in the main part of the page (`main` or `role="main"`, else an `article` that is not itself in
an `aside`) and left out beside it. On a page that marks no main part it is read, unless more than
three quarters of its letters and digits stand in links, or the rest of the page is a script's empty
shell: a script runs, and there is no text, or less than 400 bytes of it and no more than two links
on the page. A finished page as short as that is taken for a shell too, and a note on it is left
out. This is the rule of the keeper's own page shape after `v0.1.0-rc.2`, because the keeper compares
the words of both readings to tell a short page from an unrendered one.
Headings become `#` lines, list items `- ` lines, preformatted text a fenced block. A table row
is one line with ` | ` between its cells; a row whose cells hold headings, lists or other
blocks lays the page out, and is read as those blocks. The same rules hold inside a cell and
inside preformatted text. Open shadow trees are walked. Links are collected separately, up to
500.

The walk goes 1,000 elements deep, and a tree deeper than that is cut there with
`reader_truncated` set (F9). Text over the limit is cut inside the block that crosses it. Half
of a surrogate pair in the page's text is replaced with U+FFFD, in the reader's output and in
any message of the engine that carries one.

When the script fails on a page, the engine's own layout text is read instead, within the same
limit and without the reader's rules. The trace says which reader ran. A request that needs the
rendered HTML (`raw`, `json` for a page, `keep_raw`) then fails as `render_failed`.

A document that is not HTML (JSON, XML, plain text) is taken as the server sent it. One that is
not text at all is `content_type_mismatch`.

### 5.6 Shape

| Request | Files |
|---|---|
| `shape: page` | `index`: the text, `text/plain` |
| `shape: raw` | `index`: the rendered HTML, or the document as served when it is not HTML |
| `shape: json` | `index`: a document that is not HTML, sorted and indented when it parses as JSON and that form fits in `max_bytes`, as served otherwise; for a page, the rendered HTML |
| `keep_raw: true` | adds `raw`: the rendered HTML |
| `capture: package` | `index`: a manifest (`tided.capture-package/v1`, the keeper's schema) and `text.txt`, `raw.html`, `links.txt`, `outline.txt`, `data-NN.json`, `data.json` |

`links.txt` is one `<address><tab><text>` line per link, sorted and without repeats, the
keeper's own form. `outline.txt` is the accessibility tree as indented `role "name"` lines.
`data-NN.json` are the JSON bodies the page loaded (at most 16, each at most 256 KiB), and
`data.json` lists them (`tided.browser-data/v1`).

Text is cut at `max_bytes` on a character boundary and the answer says so
(`reader_truncated`). A shape that cannot be cut (`raw`, `json`) over the limit is `too_large`.
The limit is on what is written: indenting can make a JSON document several times its size, so
the indented form is produced under the limit and given up when it passes it.
A package stays within four times `max_bytes`, which is what the keeper reads back, and its
manifest says `partial` when anything was cut. Two reads of an unchanged page give the same
bytes, so the keeper stores one version (verified by both gates).

## 6. Repositories

| Repository | Owns | Relation |
|---|---|---|
| [`tided-io/tided`](https://github.com/tided-io/tided) | The keeper, the store, the `fetch-worker` contract, robots and pacing | This driver depends on its wire contract and on nothing in its code. |
| `tided-io/tided-browser` (this one) | `tided-driver-browser` | Apache-2.0. Built with Cargo; the binary is self-contained. |
| [`tided-io/tided-plugins`](https://github.com/tided-io/tided-plugins) | `tided-driver-cdp`, `tided-driver-playwright`, document readers | Siblings. They take screenshots and offer tools; this driver does neither. |
| [`tided-io/tided-spec`](https://github.com/tided-io/tided-spec) | Published schemas | The package manifest follows the keeper's schema. |

The keeper finds the driver as `tided-driver-browser` on `PATH`, or at the path in
`TIDED_DRIVER_BROWSER`, when a module or a one-shot fetch names the driver `browser`. To build
the two together: `cargo build --release` here, then run the keeper with
`TIDED_DRIVER_BROWSER=<checkout>/target/release/tided-driver-browser`.

Dependency direction is one way. A change to the contract is made in `tided-io/tided` first;
this repository follows it and its keeper gate (§9) shows the two still agree.

## 7. Build roadmap

| Slice | Delivers | Exit |
|---|---|---|
| M0 | One page read through a guarded browser, for the keeper | `sh hack/acceptance/m0.sh` prints `m0: PASS`; `sh hack/acceptance/m0_keeper.sh` prints `m0_keeper: PASS`. Done. |
| M1 | A second platform and a second engine: the M0 gates on Linux; a bench that reads one page set through each candidate engine and records pages read correctly, time and memory; use of an engine that is already running | `sh hack/acceptance/m1.sh` (a skeleton today, red) |
| M2 | A first release: tagged version, built binaries with checksums, the install path checked on a clean machine | `sh hack/acceptance/m2.sh` (a skeleton today, red) |

[docs/PHASES.md](PHASES.md) holds the same slices as the ledger of record.

## 8. Risks and mitigations

| Risk | Basis | Mitigation | Still to verify |
|---|---|---|---|
| A browser version ignores a proxy flag and connects directly. | Inferred: the guard rests on three start-up flags (§3). | Each fetch fails unless the proxy recorded a connection to the requested host. The gate's canary listener shows no unrouted traffic. The trace names the browser version. | Other Chromium-family browsers and versions; Linux. |
| The browser's own connections leak the fact of a fetch. | Verified (F1). | Refused at the proxy as `unrequested`. | Whether other engines make such connections. |
| A page exhausts memory or processor time. | Inferred; not measured. | The deadline, the keeper's own kill of the driver's process group, byte limits on every file. | A memory ceiling per fetch. |
| A fault in the engine lets a page act as the user. | Inferred: the engine runs with the user's rights. | The engine's sandbox stays on; the profile is thrown away. The driver is not a jail. | Running the browser under a separate user or a container is the operator's choice; M1 records what works on Linux. |
| A name answers with a public address when checked and a private one when used. | Inferred from the code path. | The proxy connects to the address it vetted (§5.3). | A hermetic real-browser case; unit tests cover the proxy alone. |
| Text in a page is read by a model as an instruction. | Reported: [DR-008](https://github.com/tided-io/tided/blob/main/docs/decisions/DR-008-untrusted-content-mcp-envelope.md). | The driver returns page text as data. The keeper frames it as untrusted content on every read. | None in this repository. |
| An engine update changes behaviour the driver rests on. | Inferred: which requests are held, how a page settles and the three proxy flags are the engine's behaviour (§3). | Both gates run against the installed browser; the trace records the version. | A gate run per browser release. |
| A site that sends an incomplete certificate chain fails. | Inferred, not run: the engine fetches the missing certificate from a host no request of the page named, which the proxy refuses. | The failure is typed (`tls_failure`). | A real case, and whether to approve such fetches. |
| A page's timers make a read slower and bring nothing. | Verified on loopback pages (§9): a page with a clock that sets a timer every second, and a page that reports a visit two seconds in, are read seconds later than they were. | The bounds of §5.5. A `render_wait_ms` is one limit for both kinds of wait. The trace says what was waited for. | How often pages on the web set such timers, and what a read costs at the median over a page set: the bench of M1. |
| A page goes from one document it made up to the next without end: a `blob:` address, or one its service worker answers. | Verified on two loopback pages: 78.1 s, no request to the site for such a document, `timeout`. The engine reports none that could be held. | The deadline. | What a service worker asks the site for meanwhile is neither held nor counted (F3, F21). |
| A page needs more moves than the driver follows, or to go to an address that was loaded twice. | Inferred: five moves are what the keeper follows, and a page that sets a cookie needs two loads. | The answer is typed (`redirect_refused`) or the page as it stands, and the trace names the move that was not followed. | How many moves pages on the web make: the bench of M1. |
| A page reached from a timer brings its own content from a timer. | By design: a fetch waits for the timers of one document (§5.5). Seen on a loopback page: the second document was read without its late text. | A `wait_selector` is waited for on whichever document the frame shows. | The same bench. |
| A page reads or changes the count the driver keeps in it. | By design: the count is in plain sight at `window.tidedTimers`. | The driver reads two numbers, the name of the document and the cookies it began with, and writes one thing: that the count is closed. A page that writes to it gains a wait of 10 s at most, which it could have by setting a timer, or a second load, which it could have by changing a cookie. | None. |
| A page behaves differently with its timers wrapped. | Inferred: the wrappers are not the engine's own functions and a page can tell. The gate case "the count of a page's timers holds to its bounds, and a counted timer runs as it would" shows ids, arguments, `this`, handlers given as text and clearing unchanged. | Nothing is disguised: a page that refuses a client with wrapped timers gives its answer to this one. | A page that checks its timer functions; none seen. |
| A page sends the frame to another program's scheme (`mailto:`, an application's own). | Inferred: headless Chrome starts no other program. Not tested, because a test could start one. | A request the driver holds with a scheme other than `http` and `https` is failed (§5.5). Whether such a navigation is held at all is not verified. | A test in a container. |

## 9. Verification

Machine: Apple M4 Max, macOS 26.7.3, Google Chrome 159.0.8154.113, rustc 1.101.0, Python
3.11.12. Date: 2026-12-26; the checks of the wait, of the selector and of a page's moves,
2026-12-29.

| Command | Establishes | Result |
|---|---|---|
| `cargo test --locked` | The guard's ranges, the proxy's refusals, the session and its wait against a scripted engine, shaping and limits, typed failures, the user agent, the keychain and the preload settings | 105 passed |
| `sh hack/acceptance/m0.sh` | 50 cases with a real browser on a loopback site: reading, a note and a sidebar, a form with controls named like its own properties, a body that a timer brings, one that does not come, the bounds of the timer count, a page that goes on loading itself again, one that is reached by a redirect or a form from its own address, one that keeps sending its frame on, one that writes itself anew, one that writes the page proper over itself, a frame in the page, frames that go on loading themselves again, a request left open, the text a worker brings, a selector that never appears, an address named to be loaded ahead of a visit, refusals, the host rule with its control, limits, a frame sent to an address that does not load, how the browser is ended, and clean-up after a signal, a kill and a group kill | `m0: PASS` |
| `TIDED_BIN=<keeper> sh hack/acceptance/m0_keeper.sh` | A keeper finds the driver, reads a body that a timer brings, types its refusals, reports a selector that never appears as a failure, stores and re-reads kept modules, and stores an unchanged page once; on six pages with notes and sidebars its own reading and the driver's have the same words | `m0_keeper: PASS` with a build of the keeper's `main`. With `v0.1.0-rc.2`, which leaves every `aside` out, the last line names that comparison as not run |
| `sh hack/ci.sh` | All of the above with format, lints and the scrub | `GREEN` |

What the wait of §5.5 brings and costs (verified 2026-12-29). Each run is the release build
started as the keeper starts it,
`echo '{"source":"http://127.0.0.1:<port>/<page>"}' | TIDED_ALLOW_LOOPBACK=1 target/release/tided-driver-browser`,
against `python3 hack/acceptance/site.py <state file>`. "Before" is the build of the commit
before the change (`edcae09`). The time is from the start of the driver to its answer, at the
median of 5 runs for each build, taken in turn.

| Page of the gate's site | Before | After | What was read |
|---|---|---|---|
| `/static.html`, no script | 0.98 s | 0.97 s | The same. |
| `/app.html`, built by script | 0.99 s | 0.97 s | The same. |
| `/ticker.html`, a repeating timer | 0.98 s | 1.00 s | The same. |
| `/late.html`, a timer adds text after 1.5 s | 1.00 s | 2.49 s | The late text, which was left out before. |
| `/timer.html`, a timer asks for the body 3.7 s in | 1.00 s | 4.69 s | The body, which was left out before. |
| `/timerslow.html`, a timer asks for the body 1 s in and the answer takes 2.6 s | 0.99 s | 4.59 s | The body, which was left out before. |
| `/poll.html`, a request every 100 ms | 3.44 s | 3.44 s | The same. |
| `/chain.html`, the same with a line of timers 600 ms apart | 3.47 s | 4.23 s | The same, one step of the line on. |

Three pages whose timers bring nothing a reader wants, or little (loopback pages outside the
gate, 3 runs for each build, the same command):

| Page | Before | After | What was read |
|---|---|---|---|
| A clock: `function tick() { show(); setTimeout(tick, 1000); } tick();` | 1.01 s | 3.06 s | The same, two ticks on. |
| A notice added by `setTimeout` after 1.5 s | 1.00 s | 2.50 s | The notice, which was left out before. |
| A visit reported 2 s in by a `fetch` whose body is not read | 0.98 s | 4.54 s | The same. The wait ended as `settle_time` (F12). |

The counts of F14 and F15 come from the same command, those of the build "before" from 2026-12-28
and those of "after" from 2026-12-29. The site counts its requests at `/__hits`. `/reload.html`,
`/onward.html` and `/reloadslow.html` were read once with the build "before" and three times with
"after", and `/reloadslow.html` once more with the build of the commit before the bound on moves.
`/reloadlate.html?N` was read twice with each build for every N from 530 to 590 in steps of 10; N
is the time in milliseconds between the load event and the page's first try to load itself again.
F17 was measured with a build from before that change (`/closemove.html?N`), F18 with "before"
(`/forth.html`). F19, F20 and the first part of F21 were measured with a build from before those
changes (`/workertext.html?1500`, `/leaving.html`, `/shell.html`, `/ahead.html`), the second part on a
loopback page outside the gate, 28 fetches with each build. F22 was measured with the build of the
commit before that change and the one after it (`/reloadeager.html`, 20 fetches with each), and F23
in the same way (`/reloadbusy.html`, 1 and 20 fetches).

Not run: Linux and Windows; Chromium, Edge and Brave; a case of the gates that reaches the
deadline (the `blob:` page of §8 did, outside them); a real-browser case for a name that resolves
to a private address (unit tests cover it at the proxy); memory use of a fetch; an incomplete
certificate chain; a frame sent to another program's scheme; the wait of §5.5 on pages of the web
(every measurement of it is on a loopback page).

## 10. Prerequisites and decisions

Prerequisites: a Chromium-family browser on the machine; a Rust toolchain to build; Python 3
for the gates; a TIDED keeper for the keeper gate.

Settled:

- The licence is Apache-2.0 with DCO sign-off.
- The driver wraps an engine and writes none.
- The browser's only route is the driver's proxy, and only approved hosts are reached.
- CDP runs on pipes. No debugging port is opened.
- One fetch is one browser and one profile, ended by a supervisor.
- The timers a page sets are counted in plain sight and within fixed bounds: the count and the
  functions that keep it are the page's to read.
- A page's moves are followed within fixed bounds: five in a fetch, and none to an address that
  was loaded twice.
- No feature works around a refusal by a site.
- The keeper's `-auto` starts this driver before its other browser drivers to read the text of a
  page (`tided-io/tided`, `docs/design/typed-fetch-results.md` §3.6; keepers after `v0.1.0-rc.2`).

Open, with the phase that settles each:

| Decision | Effect | Phase |
|---|---|---|
| Which engines the driver supports besides Chrome | Start time, memory, which pages read correctly | M1 |
| How the guard holds for an engine that is already running (`TIDED_CDP_URL` is not read today) | Whether a shared engine can be used at all | M1 |
| Reaching the web through an operator's upstream proxy (the guard proxy connects directly today) | Use behind a corporate proxy | M1 |
| A WebSocket or a service worker to a host no page request named (refused today) | Pages that load data only that way read without it | M1 |
| Windows (process groups and pipes differ) | A third platform | after M2 |
| What `tided-driver-cdp` and `tided-driver-playwright` answer when a selector never appears (the page, today: reported from `drivers/cdp/cdp.go` and `drivers/playwright/lib.mjs` at `52d35c7`) | One answer to one request, whichever driver ran | `tided-io/tided-plugins` |
