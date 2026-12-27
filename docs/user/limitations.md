# Limits

What `tided-driver-browser` does not do at M0, grouped by why. Each line is the behaviour today;
[../../ROADMAP.md](../../ROADMAP.md) says which are planned to change.

## By design

- **It works around no refusal.** A site that answers 403, 429 or a challenge page gets that
  answer reported. The driver names itself on every request with TIDED's user agent,
  `TIDED/0.1 (+https://tided.io/bot)`, disguises nothing about the browser, solves no challenge,
  retries nothing and does not pretend to be a person.
- **It reads one address per run.** It follows no links, fills no forms, clicks nothing and
  keeps no cookies or storage from one run to the next. A page behind a login is read as a
  visitor sees it.
- **It sends none of the caller's headers.** A request with `headers` is refused, because a
  page's requests go to hosts the caller did not name.
- **It reaches public addresses only.** Private, local, link-local and reserved addresses are
  refused, for the page asked for and for everything that page loads. `TIDED_ALLOW_LOOPBACK=1`
  allows loopback and exists for tests.
- **Images, media and fonts are not fetched.** The text and the data are what is read.
- **It takes no screenshots.** `tided-driver-cdp` and `tided-driver-playwright` in
  [`tided-plugins`](https://github.com/tided-io/tided-plugins) do.

## Not built yet

- **Linux and Windows have not been run.** The code is written for macOS and Linux and is
  type-checked for Linux by the local gate; only macOS with Chrome 159 has run it. Windows is
  not supported: the driver relies on process groups and inherited pipes.
- **Other browsers have not been run.** Chromium, Edge and Brave are found and started the same
  way; none has been through the gate.
- **It starts its own browser.** A browser that is already running cannot be used, and
  `TIDED_CDP_URL` is not read.
- **It connects directly.** A machine that reaches the web only through an upstream proxy
  (`HTTP_PROXY`, `HTTPS_PROXY`) is not served.
- **A WebSocket or a service worker to a host no request of the page named is refused.** A page
  that loads its data only that way is read without that data. The trace shows the refusal as
  `unrequested`.
- **PDF and other documents that are not text are not read.** The answer is
  `content_type_mismatch`; the keeper's readers handle those over plain HTTP.
- **The document title is not in the text.** It is the first line of `outline.txt` in a package.
- **Closed shadow trees and frames are not read.** Text inside an `iframe` belongs to another
  document and is left out.
- **A page nested more than 1,000 elements deep is cut there.** The answer has
  `reader_truncated` set. A few hundred levels further down the engine itself fails on the page,
  and the answer is `render_failed`.
- **A document that is not HTML is fetched whole.** `max_bytes` cuts or refuses it afterwards;
  the engine is not told to stop early.
- **A site that sends an incomplete certificate chain is expected to fail.** The engine fetches
  the missing certificate from a host the page did not name, and the driver refuses that host.
  This has not been run against such a site.
- **A page that hands its frame to another program is untested.** A link scheme such as
  `mailto:` is not read; whether the engine could start another program for one has not been
  tested, because the test itself could start one.

## Costs to know

- One fetch starts one browser. On the machine in the design note a fetch takes about one
  second, half of it the wait for the page to go quiet.
- A page that never goes quiet (a poller, a live feed) is read when the wait runs out: 3 s
  unless `render_wait` says otherwise.
- The browser makes connections of its own (update and sign-in hosts). The driver refuses them;
  the trace lists each as `unrequested`.
- The driver is not a jail for the browser. The engine's own sandbox stays on and the profile is
  thrown away, but the browser runs with your rights. Run the keeper under a separate user or
  in a container when you read pages you have reason to distrust.
