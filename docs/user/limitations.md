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
- **The document title is not in the text.** It is in the answer's `title`.
- **Closed shadow trees and frames are not read.** Text inside an `iframe` belongs to another
  document and is left out.
- **A note on a short page can be left out.** On a page with neither `main` nor `article`, a script
  and less than 400 bytes of text beside the `aside` parts look like a page that is not built yet,
  and those parts are left out ([contract.md](contract.md#files)).
- **A sidebar inside `main` or `article` is read** as part of the page, its links and advertising
  included.
- **Work a page puts off is waited for only when a counted timer shows it.** The driver counts
  the one-shot timers of the top frame with a delay of 0.5 s to 5 s that a page sets while it
  starts ([contract.md](contract.md#the-wait)). Content that comes from a timer of more than
  5 s, from a timer in a frame, from a handler given as text, from
  `requestAnimationFrame` or `requestIdleCallback`, on scroll or on a click is read only when it
  is there as the page goes quiet. Name a `wait_selector` and a `render_wait` for such a page. The
  same goes for a timer that runs before the page has loaded, when what it asks for comes later
  than 3 s after that.
- **A page with a worker is read when its time is over.** The browser does not tell the driver when
  a worker is done, so such a page has the 3 s of one that does not go quiet, or 2 s from the timer
  that started the worker when that is later. Name a `render_wait` for a page whose worker takes
  longer to bring its text.
- **A page is followed five times when it sends its frame on, and not when it asks for an address
  that was loaded twice.** One that goes on loading itself again is read as it stands after the
  second load; one that asks for the third before the second has been parsed to its end, or keeps
  going elsewhere, is `redirect_refused`. The two numbers cannot be set.
- **A frame in the page is held to the same numbers, unless it comes from another site.** The browser
  gives such a frame a process of its own, and what it asks for after its first document is not
  held. It goes on until the page is read.
- **A page that goes from one document it made up to the next is not bounded by those numbers.**
  Such a document (a `blob:` address, or one the page's own service worker answers) comes with no
  request that is held, and only those are counted. What the worker asks the site for is not
  counted either. The fetch ends as `timeout` when its time is over: 78 s, with no wait named. A
  page that ends on one its service worker answered is read, and `final_url` is the address the
  worker answered for. One that loads itself again in this way as its wait ends can be left while
  it is read. That fetch is `render_failed` and can be repeated.
- **A page that says "please wait" and loads itself again from a timer can be read as that.** The
  driver loads a quiet page a second time only when it has a reason to
  ([contract.md](contract.md#answer)), and one reason is that the page's cookies have changed. A
  cookie that scripts may not read (`HttpOnly`) does not count, since the page cannot tell of it.
  Name a `wait_selector` for such a page.
- **The timers of one document are waited for in a fetch.** When a page that was waited for
  sends its frame on, the next one is read when it is quiet, without what its own timers would
  bring. A `wait_selector` is looked for there for 3 s, or for the `render_wait` you name.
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

- One fetch starts one browser. On the machine in the design note a fetch of a page that sets
  no timer takes about one second, half of it the wait for the page to go quiet.
- A page that sets a timer of 0.5 s to 5 s while it starts is read after that timer has run,
  whatever the timer does. On the same machine a page with a clock that sets a timer every
  second took 3.1 s where it had taken 1.0 s, and a page that shows a notice 1.5 s in took 2.5 s
  where it had taken 1.0 s without the notice.
- A page that never goes quiet (a poller, a live feed) is read when the wait runs out: 3 s, or
  2 s after the work of its timers was last seen when that is later, and 10 s at most, unless
  `render_wait` says otherwise. For a page that writes itself over in the first 3 s this counts
  from the load event that follows.
- A page whose scripts are still busy when the wait for a `wait_selector` ends is given up to 40 s
  more to say whether the element is there.
- A `fetch` whose body the page does not read keeps a page from going quiet, because the browser
  reports no end for such a request. A page that reports a visit that way two seconds in took
  4.5 s where it had taken 1.0 s.
- The browser makes connections of its own (update and sign-in hosts). The driver refuses them;
  the trace lists each as `unrequested`.
- The driver is not a jail for the browser. The engine's own sandbox stays on and the profile is
  thrown away, but the browser runs with your rights. Run the keeper under a separate user or
  in a container when you read pages you have reason to distrust.
