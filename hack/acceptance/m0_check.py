#!/usr/bin/env python3
"""Checks the driver against a real browser and the loopback site of site.py.

usage: m0_check.py DRIVER STATE_FILE TMPDIR
Every case runs the driver as the keeper does: one JSON request on standard input, an
environment with no HOME, and a temporary directory of its own. Prints one line per case and
exits 1 when any case fails.
"""
import base64
import hashlib
import json
import os
import re
import signal
import subprocess
import sys
import time
import urllib.request

DRIVER, STATE_FILE, TMP = sys.argv[1], sys.argv[2], sys.argv[3]
PORTS = json.load(open(STATE_FILE))
SITE = "http://127.0.0.1:%d" % PORTS["site"]
FAILED = []
RAN = 0


def env(loopback=True):
    e = {"PATH": os.environ.get("PATH", ""), "TMPDIR": TMP, "TEMP": TMP, "TMP": TMP}
    if loopback:
        e["TIDED_ALLOW_LOOPBACK"] = "1"
    if os.environ.get("TIDED_BROWSER"):
        e["TIDED_BROWSER"] = os.environ["TIDED_BROWSER"]
    return e


class Answer:
    def __init__(self, proc_out, proc_err, code):
        self.code = code
        self.stdout = proc_out
        lines = [l for l in proc_out.decode("utf-8").split("\n") if l.strip()]
        self.lines = len(lines)
        self.json = json.loads(lines[0]) if lines else {}
        self.files = {f["path"]: base64.b64decode(f["content"]) for f in self.json.get("files", [])}
        self.mimes = {f["path"]: f["mime_type"] for f in self.json.get("files", [])}
        self.trace = {}
        for line in proc_err.decode("utf-8", "replace").split("\n"):
            if line.startswith('{"schema":"tided.browser-trace/v1"'):
                self.trace = json.loads(line)

    def text(self, path="index"):
        return self.files[path].decode("utf-8")

    def get(self, key, default=None):
        return self.json.get(key, default)


def run(request, loopback=True, timeout=120):
    if "source" in request and request["source"].startswith("/"):
        request = dict(request, source=SITE + request["source"])
    p = subprocess.run([DRIVER, "fetch-worker"], input=json.dumps(request).encode(), capture_output=True, env=env(loopback), cwd=TMP, timeout=timeout)
    return Answer(p.stdout, p.stderr, p.returncode)


def hits():
    with urllib.request.urlopen(SITE + "/__hits", timeout=10) as r:
        return json.load(r)


def case(name):
    def wrap(fn):
        global RAN
        RAN += 1
        try:
            fn()
            print("PASS  %s" % name)
        except AssertionError as e:
            FAILED.append(name)
            print("FAIL  %s: %s" % (name, e))
        except Exception as e:  # a crash of the check is a failure of the case
            FAILED.append(name)
            print("FAIL  %s: %s: %s" % (name, type(e).__name__, e))
        return fn
    return wrap


def eq(got, want, what=""):
    assert got == want, "%s: got %r, want %r" % (what, got, want)


def answered_once(a):
    eq(a.code, 0, "exit code")
    eq(a.lines, 1, "lines on standard output")


def fetched(a, status=200):
    answered_once(a)
    assert not a.get("error"), "error: %s" % a.get("error")
    eq(a.get("status"), status, "status")
    assert "index" in a.files, "no index file"


def failed(a, outcome=None, reason=None, status=None):
    answered_once(a)
    assert a.get("error"), "no error in %r" % a.json
    eq(a.files, {}, "files")
    if outcome is not None:
        eq((a.get("outcome"), a.get("reason")), (outcome, reason), "outcome")
    if status is not None:
        eq(a.get("status"), status, "status")


def only_the_site_was_reached(a, extra_hosts=()):
    """Every connection that was made went to the site: nothing the browser tried for itself did."""
    assert a.trace, "no trace line on standard error"
    allowed = {"127.0.0.1"} | set(extra_hosts)
    for d in a.trace["dials"]:
        if d["outcome"] == "connected":
            assert d["host"] in allowed and d["port"] == PORTS["site"], "a connection was made to %s:%s" % (d["host"], d["port"])


STATIC_TEXT = """# Tide tables
High water at 06:12 and low water at 12:40.
- First item
- Second item
  - Nested item
Port | Height
Dover | 6.1 m
```
line one
  line two
```
Next page Refresh
"""

NOTICE_TEXT = "# Harbour notice\nThe slipway is closed on Monday.\n"


@case("a static page is read as structured text with its status")
def _():
    a = run({"source": "/static.html", "shape": "page"})
    fetched(a)
    eq(a.text(), STATIC_TEXT, "text")
    eq((a.get("content_type"), a.mimes["index"], list(a.files)), ("text/plain", "text/plain", ["index"]), "shape")
    eq((a.get("final_url"), a.get("title")), (SITE + "/static.html", "Static page"), "final_url and title")
    assert a.get("raw_bytes", 0) > 0 and not a.get("reader_truncated")
    eq(a.trace["settled"], "quiet", "settled")
    assert a.trace["browser"], "the trace names no browser"
    only_the_site_was_reached(a)


@case("a page built by script is read after the script ran")
def _():
    a = run({"source": "/app.html"})
    fetched(a)
    eq(a.text(), "# Harbour prices\n- Mooring: 12\n- Slipway: 7\n", "text")
    only_the_site_was_reached(a)


@case("a package holds the text, the HTML, the outline and the JSON the page loaded")
def _():
    a = run({"source": "/app.html", "capture": "package", "driver": "browser"})
    fetched(a)
    eq(sorted(a.files), ["data-01.json", "data.json", "index", "outline.txt", "raw.html", "text.txt"], "files")
    eq((a.get("content_type"), a.get("title")), ("application/json", "Harbour"), "content_type and title")
    m = json.loads(a.text())
    eq((m["schema"], m["capture"], m["representation"], m["driver"], m["http_status"]), ("tided.capture-package/v1", "package", "rendered_dom", "browser", 200), "manifest")
    eq([x["path"] for x in m["artifacts"]], sorted(p for p in a.files if p != "index"), "artifacts")
    for x in m["artifacts"]:
        eq((x["bytes"], x["sha256"]), (len(a.files[x["path"]]), hashlib.sha256(a.files[x["path"]]).hexdigest()), x["path"])
    eq(m["features"]["coverage_status"], "complete", "coverage")
    eq(a.text("text.txt"), "# Harbour prices\n- Mooring: 12\n- Slipway: 7\n", "text.txt")
    assert "<h1>Harbour prices</h1>" in a.text("raw.html"), "raw.html is not the rendered page"
    eq(json.loads(a.text("data-01.json"))["items"][0], {"name": "Mooring", "price": 12}, "data-01.json")
    d = json.loads(a.text("data.json"))
    eq((d["schema"], d["responses"][0]["path"], d["responses"][0]["url"], d["responses"][0]["status"]), ("tided.browser-data/v1", "data-01.json", SITE + "/api/items.json", 200), "data.json")
    assert 'heading[1] "Harbour prices"' in a.text("outline.txt"), "outline: %r" % a.text("outline.txt")
    # An unchanged page is the same bytes on a second read.
    b = run({"source": "/app.html", "capture": "package", "driver": "browser"})
    eq({p: hashlib.sha256(c).hexdigest() for p, c in b.files.items()}, {p: hashlib.sha256(c).hexdigest() for p, c in a.files.items()}, "second read")


@case("the links of a page come out one per line in a fixed order")
def _():
    a = run({"source": "/static.html", "capture": "package"})
    fetched(a)
    eq(a.text("links.txt"), "%s/app.html\tApp\n%s/next.html\tNext page\n" % (SITE, SITE), "links.txt")
    assert 'button "Refresh"' in a.text("outline.txt"), "outline: %r" % a.text("outline.txt")


@case("a redirect is followed and the final address reported")
def _():
    a = run({"source": "/redirect"})
    fetched(a)
    eq((a.get("final_url"), a.text()), (SITE + "/static.html", STATIC_TEXT), "redirect")


@case("a refusal by the site is its status and no content")
def _():
    for path, status in (("/missing", 404), ("/empty404", 404), ("/forbidden", 403), ("/busy", 429), ("/error", 500)):
        a = run({"source": path})
        failed(a, status=status)
        eq(a.get("outcome", ""), "", "%s: the keeper classes a status" % path)
    eq(run({"source": "/busy"}).get("retry_after_s"), 7, "retry_after_s")
    # A fetch that failed keeps what the run saw of the page in its trace.
    a = run({"source": "/forbidden"})
    assert a.trace["browser"] and a.trace["settled"] == "quiet" and a.trace["requests"] >= 1, a.trace
    # A refusal stands as it is. The page below would send its frame to a page that answers 200
    # four seconds later: the driver does not wait on the timers of a page that refused.
    a = run({"source": "/refusedtimer"})
    failed(a, status=403)
    eq(a.get("outcome", ""), "", "/refusedtimer: the keeper classes a status")
    assert a.trace["waited_ms"] < 2500 and "deferred" not in a.trace, a.trace


@case("a redirect to a private or local address is refused")
def _():
    for path in ("/toprivate", "/tometadata"):
        failed(run({"source": path}), "failed_permanent", "redirect_refused")
    a = run({"source": "/tofile"})
    failed(a)
    assert a.get("outcome") in ("failed_permanent", "failed_retryable"), a.json


@case("a page that sends the frame elsewhere is read where it ends")
def _():
    a = run({"source": "/jsmove.html"})
    fetched(a)
    eq((a.get("final_url"), a.text()), (SITE + "/static.html", STATIC_TEXT), "moved")
    failed(run({"source": "/jsmissing.html"}), status=404)
    # A move the page puts off with a timer is followed like one it makes at once.
    a = run({"source": "/timermove.html"})
    fetched(a)
    eq((a.get("final_url"), a.text()), (SITE + "/static.html", STATIC_TEXT), "moved from a timer")
    # The page it goes to may take longer to answer than the wait that is named.
    a = run({"source": "/slowmove.html", "render_wait_ms": 1000})
    fetched(a)
    eq((a.get("final_url"), a.text()), (SITE + "/slow.html", "Tide report.\n"), "moved to a slow page")
    # Going back is a move like any other.
    a = run({"source": "/forth.html"})
    fetched(a)
    eq((a.get("final_url"), a.text()), (SITE + "/forth.html", "Tide report.\n"), "gone back to")
    # Around the moment the driver closes the count of timers: whichever comes first, the page
    # that is read is whole, with the text that its own timer brings.
    for ms in (505, 515, 525):
        a = run({"source": "/closemove.html?%d" % ms})
        fetched(a)
        assert a.text() in ("Before.\n", "Early text.\nLate text.\n"), (ms, a.text())
    # A request that the page left open is not waited for: the engine tells of no end to it.
    a = run({"source": "/leaving.html"})
    fetched(a)
    eq((a.text(), a.trace["settled"]), (STATIC_TEXT, "quiet"), "left with a request open")
    assert a.trace["waited_ms"] < 1500, a.trace["waited_ms"]
    # A page that was held for the selector and not for its timer leaves that wait to the next.
    a = run({"source": "/stopover.html", "wait_selector": "#notice"})
    fetched(a)
    eq((a.get("final_url"), a.text()), (SITE + "/timer.html", NOTICE_TEXT), "moved after a timer")


@case("a frame in the page is no move of the page")
def _():
    # The page adds the frame after it has loaded. Its document goes on to one that takes 2.5 s to
    # answer: until then the page is not quiet, and it has its 3 s.
    a = run({"source": "/framed.html"})
    fetched(a)
    eq((a.get("final_url"), a.text(), a.trace["refused"]), (SITE + "/framed.html", "Tide report.\n", []), "framed")
    assert a.trace["waited_ms"] < 4500, a.trace["waited_ms"]


def loads(path, request):
    """What the driver answered for a page, and how often the site was asked for that page."""
    before = hits()["paths"].get(path, 0)
    a = run(dict(request, source=path + request.pop("query", "")))
    return a, hits()["paths"].get(path, 0) - before


@case("a page that goes on loading itself again is loaded twice at most, and read")
def _():
    # At once: the third request is given up, and the page is read as it stands.
    a, n = loads("/reload.html", {})
    fetched(a)
    eq((n, a.text(), a.trace["refused"]), (2, "Tide report.\nLoad 2.\n", [SITE + "/reload.html: not loaded again"]), "at once")
    # As it has been parsed, and before it has loaded: it is all there.
    a, n = loads("/reloadparsed.html", {})
    fetched(a)
    eq((n, a.text(), a.trace["refused"]), (2, "Tide report.\nLoad 2.\n", [SITE + "/reloadparsed.html: not loaded again"]), "once parsed")
    # The load that a redirect brings is one of the two.
    before = hits()["paths"]["/reload.html"]
    a = run({"source": "/toreload"})
    fetched(a)
    eq((hits()["paths"]["/reload.html"] - before, a.text()), (2, "Tide report.\nLoad 2.\n"), "behind a redirect")
    # From a timer that is waited for: the page had gone quiet before, and is read as it stands.
    # The cookie it came with is no reason to load it again.
    a, n = loads("/reloadslow.html", {})
    fetched(a)
    eq((n, a.text(), a.trace["refused"]), (1, "Tide report.\nLoad 1.\n", [SITE + "/reloadslow.html: not loaded again"]), "from a timer")
    # The same at an address its scripts have put in place of its own.
    a, n = loads("/reloadview.html", {})
    fetched(a)
    eq((n, a.text(), a.trace["refused"]), (1, "Tide report.\nLoad 1.\n", [SITE + "/reloadview.html?view=1: not loaded again"]), "at the address it shows")
    # From a timer, for each reason to load a quiet page again: it has changed its cookies, it
    # shows no text, or the element that is waited for is not in it. The timers of the next
    # document are not waited for, so it does not come to ask a third time.
    for path, request, text in (
        ("/reloadcookie.html", {}, "Tide report.\nLoad 2.\n"),
        ("/reloadblank.html", {}, "Tide report.\n"),
        ("/reloadready.html", {"wait_selector": "#ready"}, "Tide report.\nLoad 2.\nReady.\n"),
    ):
        a, n = loads(path, request)
        fetched(a)
        eq((n, a.text(), a.trace["refused"]), (2, text, []), path)
    # A page that needs its second load and asks for it at once.
    a, n = loads("/reloadonce.html", {})
    fetched(a)
    eq((n, a.text()), (2, "Tide report.\nLoad 2.\n"), "once")
    # Around the moment the driver reads: the frame stays where it is, whichever comes first.
    for ms in (500, 520, 540, 560):
        a, n = loads("/reloadlate.html", {"query": "?%d" % ms})
        fetched(a)
        assert a.text().startswith("Tide report.\nLoad ") and n <= 2, (ms, n, a.text())
    # Every millisecond until it is left. The last of those requests can be held when the second
    # document is there, and that one is read all the same.
    for _ in range(3):
        a, n = loads("/reloadeager.html", {})
        fetched(a)
        eq((n, a.text()), (2, "Tide report.\nLoad 2.\n"), "every millisecond")
    # From a script that is busy until it asks. The page cannot take back the load that the driver
    # orders for it.
    a, n = loads("/reloadbusy.html", {})
    fetched(a)
    eq((n, a.text()), (2, "Tide report.\nLoad 2.\n"), "from a busy script")
    # Before the answer to its last request is there: the page takes each load back for the next,
    # and is read as it stands once it has sent its frame on five times.
    a, n = loads("/reloadlost.html", {})
    fetched(a)
    eq(a.text(), "Tide report.\nLoad 1.\n", "faster than it is answered")
    assert n <= 6, n
    # Once, with an answer from its own service worker that takes longer than a page has to go
    # quiet. The browser tells of such a request and does not hold it, and the site is not asked.
    a, n = loads("/ownworker.html", {})
    fetched(a)
    eq((n, a.text()), (1, "Tide report.\n"), "answered by its own worker")
    # As often as it can: the wait still ends, and the trace counts what was let through.
    a, n = loads("/reloadoften.html", {})
    fetched(a)
    assert a.text().startswith("Tide report.\nLoad ") and n <= 2, (n, a.text())
    assert a.trace["waited_ms"] < 12500 and a.trace["requests"] <= n + 1, a.trace


@case("a frame in the page that goes on loading itself again is loaded twice at most")
def _():
    before = hits()["paths"]
    a, n = loads("/frames.html", {})
    fetched(a)
    eq((n, a.text()), (1, "Tide report.\n"), "the page")
    after = hits()["paths"]
    for path in ("/reloadearly.html", "/reload.html"):
        eq(after.get(path, 0) - before.get(path, 0), 2, "requests for the frame at %s" % path)
    assert a.trace["waited_ms"] < 2500, a.trace["waited_ms"]


@case("a redirect to its own address and a form posted to it are no loads of a page")
def _():
    a, n = loads("/zone.html", {})
    fetched(a)
    eq((n, a.text(), a.trace["refused"]), (3, "Tide report.\n", []), "a redirect")
    a, n = loads("/form.html", {})
    fetched(a)
    eq((n, a.text(), a.trace["refused"]), (2, "Tide report.\n", []), "a form")
    # A form that brings no document leaves the page what it was: the page then asks for itself
    # from a timer, and is read as it stands.
    a, n = loads("/reloadform.html", {})
    fetched(a)
    eq((n, a.text(), a.trace["refused"]), (1, "Tide report.\nLoad 1.\n", [SITE + "/reloadform.html: not loaded again"]), "a form that brings nothing")


@case("a page that keeps sending its frame on is a failure, never content")
def _():
    # The first document and five moves, as many redirects as the keeper follows.
    a, n = loads("/onward.html", {})
    failed(a, "failed_permanent", "redirect_refused")
    assert n == 6 and a.get("error").endswith("at last to %s/onward.html?6: redirect limit reached" % SITE), (n, a.get("error"))
    # Two pages that send the frame to each other: neither is asked for a third time.
    before = hits()["paths"].get("/back.html", 0)
    a, n = loads("/there.html", {})
    failed(a, "failed_permanent", "redirect_refused")
    eq((n, hits()["paths"].get("/back.html", 0) - before), (2, 2), "requests for the two pages")
    # A page that loads itself again before it has loaded. The engine leaves off reading it at
    # that script, so the page is there only in part.
    a, n = loads("/reloadearly.html", {})
    failed(a, "failed_permanent", "redirect_refused")
    eq(n, 2, "requests for a page that does not come to load")


@case("a page that sends the frame to an address that does not load is a failure, never content")
def _():
    # The engine shows a page of its own for an address it could not load. That page is no
    # answer from any server and is never handed on as the page.
    a = run({"source": "/jsdead.html"})
    failed(a, "failed_retryable", "connection_failed")
    assert "127.0.0.1:%d" % PORTS["dead"] in a.get("error"), a.get("error")
    for path in ("/jsprivate.html", "/metaprivate.html"):
        a = run({"source": path})
        failed(a, "failed_permanent", "redirect_refused")
        # The engine may try a connection of its own for the address before the request is held.
        # The proxy is what stops it: nothing approved the host, so nothing was connected.
        asked = {d["outcome"] for d in a.trace["dials"] if d["host"] in ("10.255.255.1", "169.254.169.254")}
        assert asked <= {"unrequested"}, "the proxy's record for the address: %r" % asked
    # A document the page made up has no server behind it either.
    for path in ("/jsblank.html", "/jsblob.html"):
        failed(run({"source": path}), "failed_permanent", "redirect_refused")


@case("a worker's requests are held like the page's own")
def _():
    a = run({"source": "/worker.html"})
    fetched(a)
    eq(a.text(), "same-host: reached; other-host: reached; metadata: failed\n", "what the worker could reach")
    assert any("169.254.169.254" in r for r in a.trace["refused"]), "refused: %r" % a.trace["refused"]
    assert not any(d["host"] == "169.254.169.254" for d in a.trace["dials"]), "the metadata address was asked of the proxy"


@case("the text a worker brings is read")
def _():
    # The page is not told of the end of the request for a worker's script, so a page with a
    # worker is read when its 3 s are over, or 2 s after the timer that started the worker ran
    # when that is later. It is not held for the 10 s a request of the timer's own could take.
    for after, deferred in (0, None), (1500, "done"):
        a = run({"source": "/workertext.html?%d" % after})
        fetched(a)
        eq((a.text(), a.trace["settled"], a.trace.get("deferred")), ("Tide report.\nStrong tides until Friday.\n", "settle_time", deferred), "a worker started after %d ms" % after)
        assert a.trace["waited_ms"] < 5000, a.trace["waited_ms"]


def canary_record(a):
    return {d["outcome"] for d in a.trace["dials"] if d["host"] == "localhost" and d["port"] == PORTS["canary"]}


@case("a host no held request named is never reached, whatever asks for it")
def _():
    # A speculative connection, a socket and a service worker's request: none is a request the
    # page reader holds, so only the driver's proxy stands between them and the network.
    before = hits()["canary_connections"]
    a = run({"source": "/escape.html", "render_wait_ms": 20000, "wait_selector": "#done"})
    fetched(a)
    eq(a.text(), "socket: closed; service worker: failed\ndone\n", "what the page could reach")
    eq(hits()["canary_connections"], before, "connections to the canary")
    eq(canary_record(a), {"unrequested"}, "the proxy's record for the canary host")
    only_the_site_was_reached(a)


@case("the same traffic goes through once a held request has named the host")
def _():
    # The control for the case above: the probes do connect when the host is approved.
    before = hits()["canary_connections"]
    a = run({"source": "/escape.html?prime", "render_wait_ms": 20000, "wait_selector": "#done"})
    fetched(a)
    eq(a.text(), "socket: closed; service worker: reached\ndone\n", "what the page could reach")
    assert hits()["canary_connections"] >= before + 3, "connections to the canary: %d, was %d" % (hits()["canary_connections"], before)
    assert "connected" in canary_record(a), canary_record(a)


@case("a page loads nothing ahead of a visit")
def _():
    # The page names two addresses to be loaded before anyone goes there. The engine asks for
    # such an address outside the page, where the request is neither held nor counted.
    before = hits()["paths"]
    a = run({"source": "/ahead.html"})
    fetched(a)
    asked = {p: n - before.get(p, 0) for p, n in hits()["paths"].items() if n > before.get(p, 0)}
    assert "/ahead.html" in asked and not any(p.startswith("/ahead/") for p in asked), asked
    assert sum(asked.values()) <= a.trace["requests"], (asked, a.trace["requests"])


@case("a script from another host the page asks for is loaded")
def _():
    a = run({"source": "/cross.html"})
    fetched(a)
    eq(a.text(), "Own text.\nCross-host script ran.\n", "text")
    only_the_site_was_reached(a, extra_hosts=("localhost",))


@case("a dialog does not stop the read")
def _():
    started = time.time()
    a = run({"source": "/dialog.html"})
    fetched(a)
    eq(a.text(), "Before the dialog.\nAfter the dialog.\n", "text")
    assert time.time() - started < 30, "took %.1f s" % (time.time() - started)


@case("a page that writes itself anew without end is read")
def _():
    a = run({"source": "/anew.html"})
    fetched(a)
    eq(a.text(), "Tide report.\n", "text")
    assert a.trace["waited_ms"] < 5000, a.trace["waited_ms"]


@case("a page that writes the page proper over itself is read once that is done")
def _():
    # The page proper is there after 1.5 s, and its text 2 s later: past the 3 s from the first
    # load event, and within the 3 s from the one that came with the page proper.
    a = run({"source": "/shell.html"})
    fetched(a)
    eq((a.text(), a.trace["settled"]), ("# Tide warning\nStrong tides until Friday.\n", "quiet"), "text")


@case("a page that never goes quiet is read when its time is up")
def _():
    started = time.time()
    a = run({"source": "/poll.html", "render_wait_ms": 1500})
    fetched(a)
    eq((a.text(), a.trace["settled"]), ("Polling page.\n", "settle_time"), "poll")
    assert time.time() - started < 30, "took %.1f s" % (time.time() - started)


@case("a page that loads its body from a timer is read with the body, with no wait named")
def _():
    before = hits()["paths"].get("/api/notice.json", 0)
    a = run({"source": "/timer.html"})
    fetched(a)
    eq(a.text(), NOTICE_TEXT, "text")
    eq((a.trace["settled"], a.trace.get("deferred")), ("quiet", "done"), "how the wait ended")
    # The timer runs 3.5 s after it was set, as the page loads: past the 3 s a page has to go
    # quiet, with half a second for a load event that is late.
    assert 3000 <= a.trace["deferred_ms"] <= a.trace["waited_ms"] < 9000, (a.trace["deferred_ms"], a.trace["waited_ms"])
    eq(hits()["paths"].get("/api/notice.json", 0), before + 1, "requests for the body")
    # A body that is slow to come is waited for until its request is answered: this timer runs
    # after 1 s and the answer takes 2.6 s more.
    a = run({"source": "/timerslow.html"})
    fetched(a)
    eq(a.text(), "# Tide warning\nStrong tides until Friday.\n", "text behind a slow request")
    eq((a.trace["settled"], a.trace.get("deferred")), ("quiet", "done"), "how the wait for a slow request ended")
    assert 3000 <= a.trace["deferred_ms"] <= a.trace["waited_ms"] < 9000, (a.trace["deferred_ms"], a.trace["waited_ms"])
    # A wait the caller names is the one limit. The page is read at it, and the trace says a
    # timer was left.
    a = run({"source": "/timer.html", "render_wait_ms": 1000})
    fetched(a)
    eq((a.text(), a.trace["settled"], a.trace.get("deferred")), ("# Harbour notice\n", "settle_time", "unfinished"), "a named wait")
    assert 1000 <= a.trace["waited_ms"] < 2500, a.trace["waited_ms"]


@case("a body that does not come holds the wait to 10 s and no longer")
def _():
    a = run({"source": "/timernever.html"})
    fetched(a)
    eq((a.text(), a.trace["settled"], a.trace.get("deferred")), ("# Tide forecast\n", "settle_time", "unfinished"), "how the wait ended")
    assert 10000 <= a.trace["waited_ms"] < 12500, a.trace["waited_ms"]
    eq(a.trace["deferred_ms"], a.trace["waited_ms"], "the work was still going on when the wait ended")


@case("timers that set timers without end do not hold the wait")
def _():
    # Two timers down the chain are counted and run in the first 1.2 s. The network never rests,
    # so the page is read 2 s after the work of those two was last seen, which is a little past
    # its 3 s and far short of the 10 s a timer that is still to run may take.
    a = run({"source": "/chain.html"})
    fetched(a)
    assert a.text().startswith("Chain page.\n"), a.text()
    eq((a.trace["settled"], a.trace.get("deferred")), ("settle_time", "done"), "how the wait ended")
    assert 3000 <= a.trace["waited_ms"] < 5000, a.trace["waited_ms"]
    assert 1100 <= a.trace["deferred_ms"] < 2500, a.trace["deferred_ms"]


@case("a repeating timer is not waited for")
def _():
    a = run({"source": "/ticker.html"})
    fetched(a)
    assert a.text().startswith("Ticker page.\n"), a.text()
    eq((a.trace["settled"], a.trace.get("deferred"), "deferred_ms" in a.trace), ("quiet", None, False), "how the wait ended")
    assert a.trace["waited_ms"] < 1500, a.trace["waited_ms"]


TIMERS_TEXT = """the count is listed among the globals of the page: true
it names the document by when it began: true
a frame in the page has one: false
a timer of less than 500 ms: 0
a timer of 500 ms: 1, and its id is a number
once it is cleared: 0
a timer of 5 s: 1
a timer of more than 5 s: 0
a delay written as text: 1
how often a delay given as an object is read: 1
a repeating timer: 0
a timer cleared as a repeating one: 0
a timer cleared by its id as text with a fraction: 0
a timer given as text: 0
a counted timer runs with its arguments and the window: x y true
a timer of 5 s set once it has run: 1
timers that have run, one of which threw: 2
a timer of less than 500 ms set by a counted one: 0
a timer set by a counted one, 5 s down the chain: 1
one more than 5 s down the chain: 0
the first timer set by a counted one: 1
a timer set by that one: 0
a timer given as text still runs: ran, and a cleared one does not: true
a timer set once the page has gone quiet: 0
done
"""


@case("the count of a page's timers holds to its bounds, and a counted timer runs as it would")
def _():
    # The page reads the count itself, as any page can, and writes down what it saw.
    a = run({"source": "/timers.html", "render_wait_ms": 8000, "wait_selector": "#done"})
    fetched(a)
    eq(a.text(), TIMERS_TEXT, "what the page saw of the count")
    eq(a.trace.get("deferred"), "done", "deferred")


@case("text in an open shadow tree is read")
def _():
    a = run({"source": "/shadow.html"})
    fetched(a)
    eq(a.text(), "## Shadow heading\nSlotted text\n```\nlet berth = 4;\n  let tide = 6.1;\n```\n```\nlet tide = 6.1;\n```\n", "text")


@case("what a page does not show is left out, inside a table cell and preformatted text too")
def _():
    a = run({"source": "/unseen.html"})
    fetched(a)
    eq((a.text(), a.trace.get("reader")), ("Moor at berth 4.\nFilled:\nBook a berth\n", "script"), "unseen")
    a = run({"source": "/cells.html"})
    fetched(a)
    eq(a.text(), "Port | Height\nDover | 6.1 m\nCalais | 7.0 m\n## Left column\nLeft text.\n## Right column\n- One\n- Two\n```\nfirst\n  second\n```\n", "text")
    eq(a.trace.get("reader"), "script", "reader")


@case("a note in the main part of a page is read, and a sidebar is left out")
def _():
    note = "Moor at berth 4.\nCaution: the ramp is steep.\n"
    for name, want in (
        ("main", note + "```\n06:12 high water\n```\n```\n06:40\n```\n"),
        ("role", note),
        ("article", note),
        ("shadow", note),
        ("host", note),
        ("form", note),
        # No main part: a list of links is left out, and any other aside is read.
        ("none", "# Releases\nLatest release: 7.4\n"),
        ("share", "# Tides\nAlso: Tides of July 4\nBerth 4 is closed.\n"),
        ("slot", "# Berths\n"),
        # Beside a script's empty shell it is no sign of the page, and beside what the script built it is.
        ("shell", "Loading\n"),
        ("bare", ""),
        ("built", "Berth 4 is closed.\n" + " ".join(["High water at noon."] * 30) + "\n"),
        ("linked", "Berth 4 is closed.\nTides Berths Dues\n"),
        ("data", "Berth 4 is closed.\nTides\n"),
        ("module", "Loading\n"),
        ("short", " ".join(["High water."] * 33) + "\n"),
        ("long", "Berth 4 is closed.\n" + " ".join(["High water."] * 34) + "\n"),
    ):
        a = run({"source": "/asides/%s.html" % name})
        fetched(a)
        eq((a.text(), a.trace.get("reader")), (want, "script"), name)
    # A page that is cut at the limit is not a short one. An empty shell is still one when it is
    # what stands beside it that is cut.
    a = run({"source": "/asides/built.html", "max_bytes": 100})
    fetched(a)
    assert a.text().startswith("Berth 4 is closed.\nHigh water") and len(a.text()) <= 100, a.text()
    a = run({"source": "/asides/shell.html", "max_bytes": 16})
    fetched(a)
    eq((a.text(), bool(a.get("reader_truncated"))), ("Loading\n", False), "a note longer than the limit")


@case("a form with controls named like its own properties is read as any other")
def _():
    a = run({"source": "/names.html", "capture": "package"})
    fetched(a)
    eq(a.text("text.txt"), "# Book a crossing\nDover to Calais\nTwo sailings a day.\nBack to the timetable.\n", "text")
    eq(a.text("links.txt"), "%s/next.html\ttimetable\n" % SITE, "links")
    eq(a.trace.get("reader"), "script", "reader")


@case("half a character in a page's text does not stop the read")
def _():
    started = time.time()
    a = run({"source": "/halves.html", "capture": "package", "keep_raw": True})
    fetched(a)
    eq(a.text("text.txt"), "before \ufffd after\nNext \ufffd\n", "text")
    eq(a.text("links.txt"), "%s/next.html\tNext \ufffd\n" % SITE, "links")
    # The title of this page has a line break in it and no end: one line comes back, and 300 letters.
    eq(a.get("title"), ("Halves \ufffd " + "and more " * 60)[:300], "title")
    eq(a.trace.get("reader"), "script", "reader")
    assert "outline.txt" in a.files and "before \ufffd after" in a.text("outline.txt"), "outline: %r" % a.files.get("outline.txt")
    assert time.time() - started < 30, "took %.1f s" % (time.time() - started)


@case("a tree too deep to walk is cut, not a failure")
def _():
    a = run({"source": "/deep.html"})
    fetched(a)
    eq((a.text(), a.get("reader_truncated"), a.trace.get("reader")), ("Above the deep part.\nBelow the deep part.\n", True, "script"), "deep")


@case("a selector is waited for")
def _():
    a = run({"source": "/late.html", "render_wait_ms": 8000, "wait_selector": "#late"})
    fetched(a)
    eq((a.text(), a.trace.get("selector")), ("Early text.\nLate text.\n", "found"), "found")
    # With no wait named, an element that a timer of the page brings is found too.
    a = run({"source": "/timer.html", "wait_selector": "#notice"})
    fetched(a)
    eq((a.text(), a.trace.get("selector")), (NOTICE_TEXT, "found"), "found behind a timer")
    # A page too busy to say so before the wait is over has longer to answer the last time.
    a = run({"source": "/busystart.html", "render_wait_ms": 1000, "wait_selector": "#notice"})
    fetched(a)
    eq((a.text(), a.trace.get("selector")), ("Tide report.\n", "found"), "found in a busy page")
    # A page may have an element by the name of what looks for a selector.
    a = run({"source": "/named.html", "wait_selector": "#notice"})
    fetched(a)
    eq((a.text(), a.trace.get("selector")), ("Tide report.\n", "found"), "found beside a form of that name")


@case("a selector that never appears is a timeout, never a page")
def _():
    a = run({"source": "/late.html", "render_wait_ms": 600, "wait_selector": "#never"})
    failed(a, "failed_retryable", "timeout")
    assert re.search(r'nothing matched the selector "#never" in the \d+\.\d s waited', a.get("error")), a.get("error")
    # The trace still says what the run saw: which browser, how the wait ended, what was asked.
    eq((a.trace.get("selector"), a.trace["settled"]), ("missing", "settle_time"), "trace")
    assert a.trace["browser"] and a.trace["requests"] >= 1 and 600 <= a.trace["waited_ms"] < 2000, a.trace
    # With no wait named, a page with nothing still to come has the 3 s a page has to go quiet.
    a = run({"source": "/static.html", "wait_selector": "#never"})
    failed(a, "failed_retryable", "timeout")
    assert 3000 <= a.trace["waited_ms"] < 4500, a.trace["waited_ms"]
    # A selector the browser does not take can never match. That is the caller's to put right,
    # so it is not a failure to try again, and it is said before the site is asked for anything.
    a, n = loads("/missing", {"wait_selector": "p["})
    failed(a, "failed_config", "invalid_request")
    assert '"p["' in a.get("error"), a.get("error")
    eq((n, a.trace["requests"], a.get("status", 0)), (0, 0, 0), "requests of the site")
    # A refusal by the site is still its status.
    a = run({"source": "/missing", "render_wait_ms": 600, "wait_selector": "#never"})
    failed(a, status=404)
    eq(a.get("outcome", ""), "", "the keeper classes a status")


@case("images, media and fonts are not fetched")
def _():
    a = run({"source": "/img.html"})
    fetched(a)
    eq(a.text(), "Text beside an image.\n", "text")
    assert a.trace["skipped"] >= 2, "skipped: %r" % a.trace["skipped"]
    paths = hits()["paths"]
    eq([paths.get(p, 0) for p in ("/pixel.png", "/font.woff2", "/clip.mp4")], [0, 0, 0], "requests that reached the site")


@case("a document that is not HTML is read as the server sent it")
def _():
    a = run({"source": "/data.json", "shape": "json"})
    fetched(a)
    eq((a.get("content_type"), a.text()), ("application/json", '{\n  "a": "x",\n  "b": [\n    1,\n    2\n  ]\n}\n'), "json")
    a = run({"source": "/data.json", "shape": "raw"})
    fetched(a)
    eq((a.get("content_type"), a.text()), ("application/json", '{"b":[1,2],"a":"x"}'), "raw")
    a = run({"source": "/feed.xml", "shape": "raw"})
    fetched(a)
    # The browser names the type by what it finds in the document.
    assert a.get("content_type", "").endswith("xml"), a.get("content_type")
    # What a feed or a file calls itself is in it, and it is no page.
    eq(a.get("title"), None, "title")
    eq(a.text(), '<?xml version="1.0"?><rss version="2.0"><channel><title>Feed</title></channel></rss>', "xml")
    failed(run({"source": "/paper.pdf"}), "failed_permanent", "content_type_mismatch")
    # Nothing in it can match a selector, which is no reason to say that the page was slow.
    failed(run({"source": "/paper.pdf", "wait_selector": "#notice"}), "failed_permanent", "content_type_mismatch")
    # A page asked for as JSON is a page: its rendered HTML, never its text parsed as a number.
    a = run({"source": "/static.html", "shape": "json"})
    fetched(a)
    assert a.get("content_type") == "text/html" and "<h1>Tide tables</h1>" in a.text(), a.get("content_type")


@case("the byte limit is held")
def _():
    a = run({"source": "/big.html", "max_bytes": 65536})
    fetched(a)
    assert a.get("reader_truncated") is True and len(a.files["index"]) <= 65536, (a.get("reader_truncated"), len(a.files["index"]))
    # One block longer than the limit is cut, not emptied.
    assert len(a.files["index"]) > 65000 and a.text().startswith("tide tide tide"), (len(a.files["index"]), a.text()[:40])
    failed(run({"source": "/big.html", "shape": "raw", "max_bytes": 65536}), "failed_config", "too_large")
    # A JSON document is 60,003 bytes as served and two and a half times that indented: it is
    # kept as served, within the limit. Over the limit as served, it is refused whole.
    a = run({"source": "/numbers.json", "shape": "json", "max_bytes": 65536})
    fetched(a)
    eq((len(a.files["index"]), a.text()[:8], a.get("content_type")), (60003, "[1,1,1,1", "application/json"), "numbers.json")
    failed(run({"source": "/numbers.json", "shape": "json", "max_bytes": 1000}), "failed_config", "too_large")
    a = run({"source": "/unicode.html", "max_bytes": 1000})
    fetched(a)
    assert a.get("reader_truncated") is True and len(a.files["index"]) <= 1000
    a.text()  # still whole characters


@case("failures before and around the browser are answered by kind")
def _():
    import socket
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    closed = s.getsockname()[1]
    s.close()
    failed(run({"source": "http://127.0.0.1:%d/" % closed}), "failed_retryable", "connection_failed")
    failed(run({"source": "/static.html", "browser_path": "none"}), "failed_config", "no_browser")
    failed(run({"source": "/static.html", "shape": "feed"}), "failed_config", "invalid_request")
    failed(run({"source": "/static.html", "capture": "screenshot"}), "failed_config", "invalid_request")
    p = subprocess.run([DRIVER], input=b"not json", capture_output=True, env=env(), cwd=TMP, timeout=30)
    failed(Answer(p.stdout, p.stderr, p.returncode), "failed_config", "invalid_request")


@case("the driver answers when nobody reads its standard error")
def _():
    r, w = os.pipe()
    os.close(r)
    try:
        p = subprocess.run([DRIVER, "fetch-worker"], input=json.dumps({"source": SITE + "/static.html"}).encode(), stdout=subprocess.PIPE, stderr=w, env=env(), cwd=TMP, timeout=120)
    finally:
        os.close(w)
    a = Answer(p.stdout, b"", p.returncode)
    fetched(a)
    eq(a.text(), STATIC_TEXT, "text")


@case("loopback is refused outside tests, before any browser starts")
def _():
    before = hits()["paths"].get("/static.html", 0)
    for source in (SITE + "/static.html", "http://localhost:%d/static.html" % PORTS["site"]):
        a = run({"source": source}, loopback=False)
        failed(a, "failed_config", "blocked_host")
        eq(a.trace, {}, "a browser was started")
    eq(hits()["paths"].get("/static.html", 0), before, "requests that reached the site")


USER_AGENT = "TIDED/0.1 (+https://tided.io/bot)"


@case("every request a site saw named TIDED as the client")
def _():
    a = run({"source": "/whoami.html"})
    fetched(a)
    eq(a.text(), "document: %s\nscript: %s\nrequest: %s\n" % (USER_AGENT, USER_AGENT, USER_AGENT), "text")
    only_the_site_was_reached(a)
    # The page above, and every page the cases before it read.
    eq(sorted(hits()["agents"]), [USER_AGENT], "user agents the site saw")


def browsers():
    """The processes of browsers this gate's driver started: they carry the gate's directory."""
    out = subprocess.run(["ps", "-axo", "pid=,command="], capture_output=True, text=True).stdout
    return [l for l in out.split("\n") if ("--user-data-dir=%s/tided-browser-" % TMP) in l]


def profiles():
    return [n for n in os.listdir(TMP) if n.startswith("tided-browser-")]


def wait_for(cond, seconds):
    until = time.time() + seconds
    while time.time() < until:
        if cond():
            return True
        time.sleep(0.1)
    return cond()


# In place of a browser: writes down what it is told, and answers nothing. It does so in a session
# of its own, which is not ended with the browser, until the driver has let go of the pipe.
STAND_IN = """#!%s
import os
os.close(4)
if os.fork() == 0:
    os.setsid()
    with os.fdopen(3, "rb") as told, open(%r, "wb") as kept:
        kept.write(told.read())
    os.rename(%r, %r)
    os._exit(0)
os.wait()
"""


@case("the browser is ended and not asked to close")
def _():
    # A page that is closed, or whose browser is, has the requests that were held for it let go,
    # and the site gets them after they were counted. A page that asks for itself without pause
    # shows that in some fetches only, so what the driver tells its browser is looked at here. The
    # stand-in hangs up at once and no page is read. That a page which was read is not closed
    # either is held by a unit test.
    browser, part, told = (os.path.join(TMP, n) for n in ("stand-in", "told.part", "told"))
    with open(browser, "w") as f:
        f.write(STAND_IN % (sys.executable, part, part, told))
    os.chmod(browser, 0o700)
    failed(run({"source": "/static.html", "browser_path": browser}), "failed_retryable", "render_failed")
    assert wait_for(lambda: os.path.exists(told), 10), "the stand-in kept nothing"
    with open(told, "rb") as f:
        methods = [json.loads(m)["method"] for m in f.read().split(b"\0")[:-1]]
    assert "Target.createTarget" in methods, methods
    assert not [m for m in methods if "close" in m.lower() or "dispose" in m.lower()], methods


@case("no browser and no profile is left after the fetches above")
def _():
    assert wait_for(lambda: not browsers(), 5), "browser processes left: %d" % len(browsers())
    eq(profiles(), [], "profile directories left")


def start_long():
    req = json.dumps({"source": SITE + "/poll.html", "render_wait_ms": 60000}).encode()
    p = subprocess.Popen([DRIVER], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env(), cwd=TMP)
    p.stdin.write(req)
    p.stdin.close()
    assert wait_for(lambda: len(browsers()) > 0, 20), "the browser did not start"
    time.sleep(1.0)
    return p


@case("asking the driver to stop ends the browser and removes the profile")
def _():
    p = start_long()
    p.send_signal(signal.SIGTERM)
    eq(p.wait(timeout=15), 128 + signal.SIGTERM, "exit code")
    assert wait_for(lambda: not browsers(), 10), "browser processes left: %d" % len(browsers())
    eq(profiles(), [], "profile directories left")


@case("a browser does not outlive a driver that is killed")
def _():
    p = start_long()
    p.kill()
    p.wait(timeout=15)
    assert wait_for(lambda: not browsers(), 15), "browser processes left after the driver was killed: %d" % len(browsers())
    assert wait_for(lambda: not profiles(), 15), "profile directories left after the driver was killed: %r" % profiles()


@case("a browser does not outlive a driver whose process group is killed")
def _():
    # What the keeper does when it cancels a fetch: it kills the driver's whole process group.
    req = json.dumps({"source": SITE + "/poll.html", "render_wait_ms": 60000}).encode()
    p = subprocess.Popen([DRIVER], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env(), cwd=TMP, start_new_session=True)
    p.stdin.write(req)
    p.stdin.close()
    assert wait_for(lambda: len(browsers()) > 0, 20), "the browser did not start"
    time.sleep(1.0)
    os.killpg(p.pid, signal.SIGKILL)
    p.wait(timeout=15)
    assert wait_for(lambda: not browsers(), 15), "browser processes left: %d" % len(browsers())
    assert wait_for(lambda: not profiles(), 15), "profile directories left: %r" % profiles()


@case("a supervisor whose driver is already gone ends what it started and removes the profile")
def _():
    # The supervisor writes one line for the driver. Here nobody is there to read it, as when
    # the driver was killed between starting the supervisor and reading the line.
    profile = os.path.join(TMP, "tided-browser-orphan")
    os.makedirs(os.path.join(profile, "home"))
    marker = "tided-gate-orphan-%d" % os.getpid()
    r, w = os.pipe()
    os.close(r)
    try:
        p = subprocess.Popen([DRIVER, "--supervise", profile, sys.executable, "-c", "import time; time.sleep(600)", marker],
                             stdin=subprocess.PIPE, stdout=w, stderr=subprocess.PIPE, env=env(), cwd=TMP)
    finally:
        os.close(w)
    try:
        eq(p.wait(timeout=20), 0, "exit code")
    finally:
        p.stdin.close()
    left = lambda: [l for l in subprocess.run(["ps", "-axo", "pid=,command="], capture_output=True, text=True).stdout.split("\n") if marker in l]
    assert wait_for(lambda: not left(), 10), "what the supervisor started is still running: %r" % left()
    assert not os.path.exists(profile), "the profile was left"


print("m0_check: %d cases, %d failed" % (RAN, len(FAILED)))
sys.exit(1 if FAILED else 0)
