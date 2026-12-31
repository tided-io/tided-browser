# Request and answer reference

`tided-driver-browser` speaks the TIDED keeper's `fetch-worker` contract: one JSON object on
standard input, one JSON object on standard output, then it exits. The contract itself is
defined in
[pluggable-drivers.md](https://github.com/tided-io/tided/blob/main/docs/design/pluggable-drivers.md)
of `tided-io/tided`. This page says what this driver does with each field.

## Running it

```
tided-driver-browser [fetch-worker] < request.json > answer.json
tided-driver-browser --version
tided-driver-browser --help
```

The keeper finds the driver as `tided-driver-browser` on `PATH`, or at the path in
`TIDED_DRIVER_BROWSER`, when a module or a one-shot fetch names the driver `browser`.

Exit status: 0 whenever an answer was written, a failure answer included. 2 for an argument the
program does not know. 128 plus the signal number when a signal ended it.

## Environment

| Variable | Effect |
|---|---|
| `TIDED_BROWSER` | Path or name of the browser to use. `none`, `disabled` or `off` means there is none. |
| `TIDED_WAIT_SELECTOR` | A selector to wait for when the request names none. The keeper sets it for `-wait-selector`. |
| `TIDED_ALLOW_LOOPBACK` | `1` allows loopback addresses. It exists for tests. |
| `TMPDIR` | Where the profile directory for the fetch is made. The keeper gives each driver run its own. |
| `PATH` | Searched for the browser by name. |

## Request

| Field | Type | This driver |
|---|---|---|
| `source` | string | The address to read. `http` or `https`, with a host, without a user name or password. Required. |
| `shape` | string | `page` (the default): text. `raw`: the rendered HTML. `json`: the document as JSON. Any other shape is refused. |
| `max_bytes` | number | The byte limit of a file. 8 MiB when absent or zero. |
| `render_wait_ms` | number | The one limit of the wait after the page loads, 60000 at most. When absent or zero the wait has two limits: 3000 for a page that does not go quiet, 10000 for one that has put work off with a timer. See [The wait](#the-wait). |
| `wait_selector` | string | A CSS selector to wait for. When the wait ends and nothing matches, no page is answered: the fetch fails as `timeout`, unless the page is no answer anyway (a 404 stays a 404, a PDF is `content_type_mismatch`). A selector the browser does not take is `invalid_request`, and the site is asked for nothing. |
| `capture` | string | `snapshot` (the default) or `package`. `screenshot` is refused. |
| `keep_raw` | boolean | Adds the rendered HTML as a second file, `raw`. |
| `browser_path` | string | Path or name of the browser for this fetch. |
| `driver` | string | Written into a package manifest. `browser` when absent. |
| `tools`, `parsers` | lists | Must be empty: the driver has no tools and applies no parsers. |
| `reader`, `precheck`, `headers`, `redirect_hosts` | | Must be absent or empty. See below. |

Other fields of the contract are passed over.

A request the driver does not offer is refused with `failed_config` / `invalid_request` and a
sentence saying which part. The reasons:

- `precheck`: the keeper reads `robots.txt` itself.
- `headers`: a page's requests go to hosts the caller did not name, so the driver sends no
  header of the caller's to any of them.
- `redirect_hosts`: the driver does not hold a fetch to a host list.
- `reader`, `parsers`, `tools`: the driver returns the whole page and nothing derived from it.

The driver starts the browser with the keeper's user agent, `TIDED/0.1 (+https://tided.io/bot)`. The
document request, the requests the page makes and the value a script reads carry it, so a site
sees the client the keeper read `robots.txt` for.

## The wait

The driver reads a page when it is done. A page is done when it is quiet: no request is in
flight, the network has said nothing for 0.5 s, and no timer the driver counts is still to run
or has just run. The wait starts when the page has loaded. It starts again for a page that then
loads the page proper and writes it over itself, when that comes within 3 s, or within the
`render_wait_ms` you name.

The driver counts the one-shot timers (`setTimeout`) a page sets while it starts, when their
delay is from 0.5 s to 5 s, and a timer that the callback of such a timer sets. A page that
shows a heading and loads its body from a timer three seconds later is therefore read with the
body. A request such a timer starts is waited for until it is answered. That holds for a timer
that runs after the page has loaded: what an earlier one asked for is waited for like any other
request. `setInterval` is never counted.

Two limits end the wait of a page that is not quiet:

| The page | Limit when no wait is named |
|---|---|
| does not go quiet: a poller, a live feed, a page with a worker | 3 s |
| has put work off: a counted timer is still to run, or a request one started has no answer yet | 10 s |

`render_wait_ms` replaces both with the one wait you name. The [trace](#trace) says which way
the wait ended and how long it was.

A `wait_selector` says what makes the page ready. The driver looks for it every 0.1 s and does
not read the page before it is there. As the wait ends it looks a last time, and a page whose
scripts are busy has longer to answer then. When the wait ends without it, a page that could have
been read is answered as a `timeout` failure that names the selector and the time waited.
Earlier builds answered such a page as read and noted `missing` in the trace, which the keeper
does not see, so the keeper reported a fetch as done whose page the caller had said was not
ready.

A page that sends its frame on is waited for again where it goes, and a selector is looked for
again there. While it is on its way nothing is read, and the address has 30 s to answer. The
timers of one document are waited for in a fetch: when a page sends its frame on after its
timers have held the wait, the next one is read when it is quiet.

To count the timers the driver runs a script in the page before the page's own scripts. It wraps
`setTimeout`, `clearTimeout` and `clearInterval` in the top frame and keeps its count at
`window.tidedTimers`. Nothing about it is hidden: a page can read the count and print the
wrappers. A timer runs when and as it would without them.
[limitations.md](limitations.md) says what is not counted and what the count costs.

## Answer

| Field | Type | Meaning |
|---|---|---|
| `files` | list | The content. Each has `path`, `content` (base64) and `mime_type`. Empty for a failure. |
| `final_url` | string | The address of the document that was read, after redirects and moves by script: the address a server answered for. A change of the address bar without a new document (`pushState`, a fragment) is not in it. |
| `content_type` | string | The type of `index`. |
| `title` | string | What an HTML page calls itself (`document.title`), at most 300 characters. Left out when it has no title, and when the driver's own reader failed on the page (`fallback` in the trace). |
| `raw_bytes` | number | The size of the rendered HTML, or of the document as served when it is not HTML. |
| `status` | number | The HTTP status of the document that was read. |
| `reader_truncated` | boolean | The text was cut: at `max_bytes`, or where the page is nested more than 1,000 elements deep. |
| `outcome`, `reason` | strings | Set for a failure the driver classes itself. |
| `retry_after_s` | number | From the site's `Retry-After` header on a refusal. |
| `error` | string | One sentence a person can read. |

A fetch that worked has files and a status from 200 to 299, and leaves `outcome` to the keeper.
A site that answered 400 to 599 comes back as that `status` with no files, and the keeper
classes it (`forbidden`, `not_found`, `rate_limited`, …).

The status and the address always belong to a document a server answered for. A page that
sends its frame on, by script or by a refresh, is read where it ends. When it ends on an
address that did not load, the answer is that failure, with no files: the engine's own error
page is never returned as content.

The driver follows five such moves in one fetch, and none that asks for an address that was loaded
twice. The address a redirect leads to counts as loaded, and the count stops no redirect. A form
posted to an address is no load of it, nor is a request that brings no document, such as a
download. A page that goes on loading itself again is read as it stands after its second load. When
it asks for the third before the second has been parsed to its end, it is there only in part, and
the answer is `redirect_refused`. The same goes for a page that wants to go elsewhere, which is not
at its end. No move is followed once the wait is over, so the page that is read stays in place.

A page that had gone quiet and then loads itself again from a timer, as a board does that
refreshes itself, is read as it stands after its first load. It is loaded a second time only when
that can bring something else: your `wait_selector` is not in it, it shows no text, or its
scripts have changed its cookies.

### Failures the driver classes

| `outcome` | `reason` | When |
|---|---|---|
| `failed_config` | `invalid_request` | The request is malformed, asks for something the driver does not offer, or names a selector the browser does not take. |
| `failed_config` | `blocked_host` | The requested address is private, local or reserved. No browser is started. |
| `failed_config` | `no_browser` | No Chromium-family browser was found. |
| `failed_config` | `too_large` | The page is larger than `max_bytes` in a shape that cannot be cut (`raw`, `json`). |
| `failed_permanent` | `redirect_refused` | The page was sent on to an address that is not read: a private address, a scheme other than `http` and `https`, or a document a script made up (`about:blank`, `blob:`). Or it kept sending its frame on: a sixth move, or one to an address that was loaded twice, by a page that was there only in part or wanted to go elsewhere. |
| `failed_permanent` | `content_type_mismatch` | The address serves something that is not text, a PDF for example. |
| `failed_permanent` | `tls_failure` | The certificate or the TLS handshake failed. |
| `failed_retryable` | `dns_failure` | The name has no address. |
| `failed_retryable` | `connection_failed` | Nothing answered at the address, or at the address the page sent its frame on to. |
| `failed_retryable` | `timeout` | The address, or one the page sent its frame on to, did not answer in 30 s, the page was not parsed to its end in 30 s, the selector that was waited for was not in the page when the wait ended, or the time for the fetch ran out: 75 s plus the wait the request names. |
| `failed_retryable` | `render_failed` | The browser did not start, ended early, or the page could not be read: it crashed, it went to another document while it was read, or its rendered HTML was asked for and could not be collected. |
| `failed_retryable` | `unclassified` | The engine reported an error the driver has no reason for. |

## Files

### Snapshot (the default)

| Shape | `index` holds | Type |
|---|---|---|
| `page` | The text of the rendered page | `text/plain` |
| `raw` | The rendered HTML; for a document that is not HTML, the document as served | `text/html`, or the document's own |
| `json` | For a document that is not HTML and parses as JSON, the same JSON sorted and indented when that form fits in `max_bytes`, and the document as served when it does not; for an HTML page, the rendered HTML | `application/json`, the document's own, or `text/html` |

The text keeps the reading order of the page. Headings are `#` lines by level, list items
`- ` lines indented by depth, table rows one line with ` | ` between cells, preformatted text a
fenced block. A table row whose cells hold headings, lists or other blocks is laying the page
out, and is read as those blocks. Left out, wherever they sit: scripts and styles, `nav` and
`footer`, form fields, images and embedded media, frames, and anything hidden. The label of a button
is read. Text in open shadow trees is included. The document title is not part of the text; it is
in the answer's `title`, and a package has it at the top of `outline.txt` as well.

An `aside` in the main part of the page is read (a note, a footnote) and one beside it is left out
(a sidebar). The main part is `main`, else an `article`. On a page with neither, an `aside` is left
out in two cases only:

- It is little more than a list of links.
- The page may not be built yet: a script runs on it, and beside its `aside` parts it has no text,
  or less than 400 bytes of text and no more than two links on the whole page.

Text longer than `max_bytes` is cut at a character boundary, inside the block that crosses the
limit. Half of a surrogate pair in a page's text comes out as U+FFFD.

### Package

`index` is a manifest in the keeper's `tided.capture-package/v1` schema: `final_url`,
`http_status`, `driver`, and for each sibling file its `path`, `mime_type`, `bytes` and
`sha256`. Its `features.coverage_status` is `complete`, or `partial` when a file was cut or left
out to stay within the size the keeper reads back.

| File | Holds | Present |
|---|---|---|
| `text.txt` | The text, as in the `page` shape | always |
| `raw.html` | The rendered HTML | for an HTML page; left out, with `partial`, when it could not be collected |
| `links.txt` | One `<address><tab><text>` line per link, sorted, without repeats, at most 500 | when the page has links |
| `outline.txt` | The accessibility tree as indented `role "name"` lines, at most 1500 | when the engine offers it |
| `data-01.json` … | The JSON bodies the page loaded, at most 16, each at most 256 KiB | when the page loaded JSON |
| `data.json` | The list of those bodies with address and status (`tided.browser-data/v1`) | with them |

## Trace

One JSON line on standard error per fetch:

```json
{"schema":"tided.browser-trace/v1","browser":"Chrome/159.0.8154.113","settled":"quiet","waited_ms":531,"reader":"script","requests":2,"skipped":0,"refused":[],"connections":12,"dials":[{"host":"example.com","port":443,"outcome":"connected"},{"host":"www.google.com","port":443,"outcome":"unrequested"}],"elapsed_ms":946}
```

(`dials` is shortened here.)

| Field | Meaning |
|---|---|
| `browser` | The engine and its version. |
| `settled` | `quiet`: the page loaded and went quiet. `settle_time`: a limit of the wait came first. `load_timeout`: the load event never came. |
| `waited_ms` | Milliseconds from the load event to the end of the wait. After a move they are those of the last document, and so is `deferred`. For a page that wrote itself over they count from the load event that started the wait again. |
| `selector` | `found` or `missing`, when a selector was asked for. With `missing` the fetch has failed: as `timeout`, or for a reason of its own (a 404, an address that was not read). |
| `deferred` | Present when the wait counted a timer of the page. `done`: every such timer ran or was cleared by the page, and what they asked for was answered. `unfinished`: the wait ended first. |
| `deferred_ms` | With `deferred`: milliseconds from the load event to the last moment that work was seen going on. |
| `reader` | `script`: the driver's reader produced the text. `fallback`: it failed on this page and the engine's own layout text was used, which applies none of the rules under [Files](#files). |
| `requests`, `skipped` | Requests of the page let through, and images, media and fonts left unfetched. |
| `refused` | Requests that were not let through, at most 8 shown: those the guard refused, and moves of the page that were not followed (`not followed`, `not loaded again`). |
| `connections` | How many connections the browser asked the proxy for. |
| `dials` | Each of them, at most 40 shown: `connected`, `unrequested` (no request of the page named the host), `blocked` (the address guard refused it), `no_address`, `unreachable`, `unsupported`. |
| `elapsed_ms` | The time the fetch took. |

A fetch that failed after the browser started keeps what the run saw: the browser, the counts,
and how the wait went when the page got that far. The proxy's record and the time are there as
well. A request that is refused before a browser starts writes no trace.

The keeper reads standard error only when a driver crashes. The trace is for you, when you run
the driver by hand to see why a page read the way it did.
