#!/usr/bin/env python3
"""A loopback site for the acceptance gates.

It serves pages a browser has to run to read, pages that refuse, and addresses that send a
reader somewhere it must not go. A second listener, the canary, counts every connection made to
it: the gates use it to show that a connection the driver refused was never made.
The site also keeps the user agent of every request it serves, so a gate can show which client a
page saw.

usage: site.py STATE_FILE
The ports are chosen by the system and written to STATE_FILE as JSON once both listeners are up.
"""
import html
import http.server
import json
import socket
import sys
import threading
import time

HITS = {}
AGENTS = {}
CANARY = {"connections": 0}
LOCK = threading.Lock()
PORTS = {}

STATIC = """<!DOCTYPE html>
<html><head><title>Static page</title><style>.x{color:red}</style></head>
<body>
<nav><a href="/app.html">App</a></nav>
<main>
<h1>Tide tables</h1>
<p>High water at <b>06:12</b> and
   low water at 12:40.</p>
<ul><li>First item</li><li>Second item<ul><li>Nested item</li></ul></li></ul>
<table><tr><th>Port</th><th>Height</th></tr><tr><td>Dover</td><td>6.1 m</td></tr></table>
<pre>line one
  line two</pre>
<p hidden>Hidden text</p>
<p style="display:none">Invisible text</p>
<a href="/next.html">Next page</a>
<button>Refresh</button>
</main>
<footer>Footer text</footer>
</body></html>
"""

APP = """<!DOCTYPE html>
<html><head><title>Harbour</title></head>
<body><div id="root">Loading</div><script src="/app.js"></script></body></html>
"""

APP_JS = """fetch('/api/items.json').then(r => r.json()).then(d => {
  const root = document.getElementById('root');
  root.innerHTML = '<h1>' + d.title + '</h1><ul>' +
    d.items.map(i => '<li>' + i.name + ': ' + i.price + '</li>').join('') + '</ul>';
});
"""

# The user agent of the document request, the one a script reads, and the one a request the page
# makes carries.
WHOAMI = """<!DOCTYPE html>
<html><head><title>Who is asking</title></head>
<body><p>document: %s</p><p id="script">waiting</p><p id="request">waiting</p>
<script>
document.getElementById('script').textContent = 'script: ' + navigator.userAgent;
fetch('/whoami.txt').then(r => r.text()).then(t => {
  document.getElementById('request').textContent = 'request: ' + t;
});
</script></body></html>
"""

ITEMS = {"title": "Harbour prices", "items": [{"name": "Mooring", "price": 12}, {"name": "Slipway", "price": 7}]}

WORKER = """<!DOCTYPE html>
<html><head><title>Worker</title></head>
<body><p id="out">waiting</p>
<script>
const w = new Worker('/worker.js');
w.onmessage = e => { document.getElementById('out').textContent = e.data; };
</script></body></html>
"""

# A worker's requests are held by the page's reader as the page's own are: one to the page's
# host, one to another host, one to a metadata address.
WORKER_JS = """const tries = [
  ['same-host', '/api/items.json'],
  ['other-host', 'http://localhost:%(canary)d/canary'],
  ['metadata', 'http://169.254.169.254/latest/meta-data/'],
];
Promise.all(tries.map(([name, url]) =>
  fetch(url, {mode: 'no-cors'}).then(() => name + ': reached', () => name + ': failed')
)).then(lines => postMessage(lines.join('; ')));
"""

# Traffic the page's reader cannot hold: a speculative connection, a socket, and a request made
# by a service worker. With ?prime the page first makes a request of its own to the same host,
# which the reader holds and lets through; without it nothing has asked for that host.
ESCAPE = """<!DOCTYPE html>
<html><head><title>Escape</title><link rel="preconnect" href="http://localhost:%(canary)d"></head>
<body><p id="out">waiting</p>
<script>
const canary = 'localhost:%(canary)d';
const results = {};
const done = () => {
  if (!('socket' in results) || !('sw' in results) || document.getElementById('done')) return;
  document.getElementById('out').textContent = 'socket: ' + results.socket + '; service worker: ' + results.sw;
  const p = document.createElement('p'); p.id = 'done'; p.textContent = 'done'; document.body.appendChild(p);
};
const probe = () => {
  const ws = new WebSocket('ws://' + canary + '/socket');
  ws.onopen = () => { results.socket = 'open'; done(); };
  ws.onerror = () => { results.socket = 'closed'; done(); };
  navigator.serviceWorker.register('/sw.js').then(() => navigator.serviceWorker.ready).then(reg => {
    navigator.serviceWorker.onmessage = e => { results.sw = e.data; done(); };
    reg.active.postMessage('http://' + canary + '/canary');
  }).catch(() => { results.sw = 'unavailable'; done(); });
  setTimeout(() => { results.socket ??= 'no answer'; results.sw ??= 'no answer'; done(); }, 8000);
};
if (location.search === '?prime') {
  fetch('http://' + canary + '/canary', {mode: 'no-cors'}).then(probe, probe);
} else {
  probe();
}
</script></body></html>
"""

SW_JS = """self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', e => e.waitUntil(self.clients.claim()));
self.addEventListener('message', e => {
  fetch(e.data, {mode: 'no-cors'}).then(() => 'reached', () => 'failed').then(r => e.source.postMessage(r));
});
"""

# The worker that answers for /ownworker.html, 6 s after it was asked.
OWN_WORKER_JS = """self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', e => e.waitUntil(self.clients.claim()));
const page = '<!DOCTYPE html><title>Worker</title><p>Tide report.</p>';
self.addEventListener('fetch', e => {
  if (e.request.mode !== 'navigate') return;
  const answer = () => new Response(page, {headers: {'Content-Type': 'text/html'}});
  e.respondWith(new Promise(ready => setTimeout(() => ready(answer()), 6000)));
});
"""

CROSS = """<!DOCTYPE html>
<html><head><title>Cross</title></head>
<body><p>Own text.</p><script src="http://localhost:%(site)d/cross.js"></script></body></html>
"""

SHADOW = """<!DOCTYPE html>
<html><head><title>Shadow</title></head>
<body><tide-card><span>Slotted text</span></tide-card>
<tide-code>let berth = 4;
  let tide = 6.1;</tide-code>
<pre>let <tide-name></tide-name> = 6.1;</pre>
<script>
for (const [name, html] of [['tide-code', '<pre><code><slot></slot></code></pre>'], ['tide-name', '<b>tide</b>']]) {
  customElements.define(name, class extends HTMLElement {
    constructor() { super(); this.attachShadow({mode: 'open'}).innerHTML = html; }
  });
}
customElements.define('tide-card', class extends HTMLElement {
  constructor() {
    super();
    this.attachShadow({mode: 'open'}).innerHTML = '<h2>Shadow heading</h2><slot></slot>';
  }
});
</script></body></html>
"""

LATE = """<!DOCTYPE html>
<html><head><title>Late</title></head>
<body><p>Early text.</p>
<script>setTimeout(() => { const p = document.createElement('p'); p.id = 'late'; p.textContent = 'Late text.'; document.body.appendChild(p); }, 1500);</script>
</body></html>
"""

# A page that loads its body from a timer. The heading is there at once. The timer runs 3.5 s
# later, which is after the time a page has to go quiet; its callback asks for the body a moment
# after that, as a callback does that waits for something first, and puts it in when it answers.
TIMER = """<!DOCTYPE html>
<html><head><title>Timer</title></head>
<body><h1>Harbour notice</h1>
<script>
setTimeout(() => {
  setTimeout(() => {
    fetch('/api/notice.json').then(r => r.json()).then(d => {
      const p = document.createElement('p'); p.id = 'notice'; p.textContent = d.text; document.body.appendChild(p);
    });
  }, 200);
}, 3500);
</script></body></html>
"""

# A page whose timer asks for a body that is slow to come: the timer runs after 1 s and the
# answer takes 2.6 s more, which is past the time a page has to go quiet.
TIMER_SLOW = """<!DOCTYPE html>
<html><head><title>Slow</title></head>
<body><h1>Tide warning</h1>
<script>
setTimeout(() => {
  fetch('/api/slow.json').then(r => r.json()).then(d => {
    const p = document.createElement('p'); p.id = 'warning'; p.textContent = d.text; document.body.appendChild(p);
  });
}, 1000);
</script></body></html>
"""

# Timers that set timers without end, on a page whose network never rests.
CHAIN = """<!DOCTYPE html>
<html><head><title>Chain</title></head>
<body><p>Chain page.</p><p id="n">0</p>
<script>
let n = 0;
const tick = () => { document.getElementById('n').textContent = String(++n); setTimeout(tick, 600); };
setTimeout(tick, 600);
setInterval(() => fetch('/api/items.json?' + Date.now()), 100);
</script></body></html>
"""

# What the driver's count of a page's timers holds, read by the page itself, and what a timer
# does while it is counted. Every first timer is set as the page loads; the lines are written
# out by the third timer of a chain, 1.5 s later. The page first replaces functions the engine
# gave it, as pages with old libraries do: the count must not have to call them.
TIMERS = """<!DOCTYPE html>
<html><head><title>Timers</title></head>
<body>
<script>
const broken = () => { throw new Error('replaced'); };
Function.prototype.apply = Function.prototype.call = Function.prototype.bind = broken;
Array.prototype.slice = Array.prototype[Symbol.iterator] = broken;
Set.prototype.add = Set.prototype.delete = Reflect.apply = broken;
const count = window.tidedTimers;
const lines = [];
const say = (what, got) => lines.push(what + ': ' + got);
const nothing = () => {};
say('the count is listed among the globals of the page', Object.keys(window).includes('tidedTimers'));
say('it names the document by when it began', count.started === String(performance.timeOrigin));
const frame = document.createElement('iframe'); document.body.append(frame);
say('a frame in the page has one', 'tidedTimers' in frame.contentWindow);
let id = setTimeout(nothing, 499); say('a timer of less than 500 ms', count.pending); clearTimeout(id);
id = setTimeout(nothing, 500); say('a timer of 500 ms', count.pending + ', and its id is a ' + typeof id);
clearTimeout(id); say('once it is cleared', count.pending);
id = setTimeout(nothing, 5000); say('a timer of 5 s', count.pending); clearTimeout(id);
id = setTimeout(nothing, 5001); say('a timer of more than 5 s', count.pending); clearTimeout(id);
id = setTimeout(nothing, '700'); say('a delay written as text', count.pending); clearTimeout(id);
let read = 0; id = setTimeout(nothing, { valueOf() { read += 1; return 700; } }); say('how often a delay given as an object is read', read); clearTimeout(id);
id = setInterval(nothing, 700); say('a repeating timer', count.pending); clearInterval(id);
id = setTimeout(nothing, 700); clearInterval(id); say('a timer cleared as a repeating one', count.pending);
id = setTimeout(() => { window.neverRan = true; }, 700); clearTimeout(id + '.5'); say('a timer cleared by its id as text with a fraction', count.pending);
id = setTimeout('window.neverRan = true', 700); say('a timer given as text', count.pending); clearTimeout(id);
setTimeout("window.fromText = 'ran'", 10);
setTimeout(function (a, b) {
  'use strict'; say('a counted timer runs with its arguments and the window', a + ' ' + b + ' ' + (this === window));
  Promise.resolve().then(() => {
    const before = count.pending; id = setTimeout(nothing, 5000); say('a timer of 5 s set once it has run', count.pending - before); clearTimeout(id);
  });
}, 500, 'x', 'y');
setTimeout(() => { throw new Error('thrown by a counted timer'); }, 500);
setTimeout(() => {
  say('timers that have run, one of which threw', count.fired);
  id = setTimeout(nothing, 499); say('a timer of less than 500 ms set by a counted one', count.pending); clearTimeout(id);
  id = setTimeout(nothing, 4500); say('a timer set by a counted one, 5 s down the chain', count.pending); clearTimeout(id);
  id = setTimeout(nothing, 4501); say('one more than 5 s down the chain', count.pending); clearTimeout(id);
  setTimeout(() => {
    setTimeout(() => {
      say('a timer given as text still runs', window.fromText + ', and a cleared one does not: ' + (window.neverRan !== true));
      say('a timer set once the page has gone quiet', late);
      for (let i = 0; i < lines.length; i++) { const p = document.createElement('p'); p.textContent = lines[i]; document.body.appendChild(p); }
      const p = document.createElement('p'); p.id = 'done'; p.textContent = 'done'; document.body.appendChild(p);
    }, 500);
    say('a timer set by that one', count.pending);
  }, 500);
  say('the first timer set by a counted one', count.pending);
}, 500);
// Outside the callback of a counted timer again, when the first three have run and the page has
// gone quiet.
let late;
const tick = setInterval(() => {
  if (count.open || count.fired < 3) return;
  clearInterval(tick);
  const before = count.pending; id = setTimeout(nothing, 700); late = count.pending - before; clearTimeout(id);
}, 50);
</script></body></html>
"""

# A page whose timer asks for a body that does not come: the timer runs after 0.6 s and the
# answer takes longer than the driver waits for one.
TIMER_NEVER = """<!DOCTYPE html>
<html><head><title>Never</title></head>
<body><h1>Tide forecast</h1>
<script>setTimeout(() => fetch('/api/never.json').then(r => r.text()).then(t => document.body.append(t)), 600);</script>
</body></html>
"""

# A page that loads itself again, and writes down how often it has been loaded in this browser.
# The placeholders are the script that sets the reload up and what the page does at that moment.
RELOAD = """<!DOCTYPE html>
<html><head><title>Reload</title></head>
<body><p>Tide report.</p>
<script>
const load = Number(sessionStorage.load || 0) + 1;
sessionStorage.load = load;
document.write('<p>Load ' + load + '.</p>');
const again = () => location.reload();
%s
</script></body></html>
"""

# What a reader must leave out wherever it sits: hidden text and navigation inside a table cell,
# a gutter of line numbers in preformatted text. The second table lays the page out and is read
# as the blocks it holds.
CELLS = """<!DOCTYPE html>
<html><head><title>Cells</title></head>
<body>
<table>
<tr><th>Port</th><th>Height</th></tr>
<tr><td><span aria-hidden="true">secret </span>Dover</td><td>6.1 m<span style="display:none"> hidden</span></td></tr>
<tr><td><nav>Menu</nav>Calais</td><td><b>7.0</b> m</td></tr>
<tr hidden><td>Hidden row</td><td>0</td></tr>
</table>
<table>
<tr><td><h2>Left column</h2><p>Left text.</p></td><td><h2>Right column</h2><ul><li>One</li><li>Two</li></ul></td></tr>
</table>
<pre><span aria-hidden="true">1 </span>first
<span aria-hidden="true">2 </span>  second</pre>
</body></html>
"""

# What a page holds and shows nowhere, in the less common ways: a box whose content the engine
# skips, a child that no slot of a closed shadow tree takes, a slot that is passed on to another
# and hidden, and the text in a bar, which is for an engine that draws none.
UNSEEN = """<!DOCTYPE html>
<html><head><title>Berths</title></head>
<body>
<p style="content-visibility: hidden">A skipped box.</p>
<tide-closed><p>No slot takes this.</p><p slot="note">Moor at berth 4.</p></tide-closed>
<tide-outer>A hidden slot has this.</tide-outer>
<p>Filled: <progress value="4" max="10">4 of 10</progress><meter value="4" max="10">4 of 10</meter></p>
<p><button>Book a berth</button></p>
<script>
for (const [name, mode, html] of [
  ['tide-closed', 'closed', '<slot name="note"></slot>'],
  ['tide-inner', 'open', '<p><slot></slot></p>'],
  ['tide-outer', 'open', '<tide-inner><slot hidden></slot></tide-inner>'],
]) {
  customElements.define(name, class extends HTMLElement {
    constructor() { super(); this.attachShadow({mode}).innerHTML = html; }
  });
}
</script></body></html>
"""

# An <aside> that is a piece of the page's text and one that stands beside it, by what marks the
# main part of the page: <main>, its role, an <article>, a <main> in a shadow tree or around one, or
# nothing. A page that marks none has its limits too: the share of the links, in any script and
# through a slot, and a page that is still an empty shell or was one.
ASIDES = {
    "main": '<article><aside>Teaser.</aside></article><div><main><p>Moor at berth 4.</p><aside>Caution: the ramp is steep.</aside>'
            '<pre>06:12 <aside>high water</aside></pre></main></div><aside>Sponsored.</aside><pre>06:40<aside>Sponsored.</aside></pre>',
    "role": '<aside>Sponsored.</aside><div role=" Main"><p>Moor at berth 4.</p><aside><aside>Caution: the ramp is steep.</aside></aside></div>',
    "article": '<svg><slot></slot></svg><article><p>Moor at berth 4.</p><aside>Caution: the ramp is steep.</aside></article><aside>Latest posts.</aside>',
    "shadow": '<aside>Sponsored.</aside><tide-page><p>Moor at berth 4.</p><aside>Caution: the ramp is steep.</aside></tide-page><script>'
              "customElements.define('tide-page', class extends HTMLElement { constructor() { super();"
              " this.attachShadow({mode: 'open'}).innerHTML = '<main><slot></slot></main>'; } });</script>",
    "host": '<main><p>Moor at berth 4.</p><tide-note></tide-note></main><aside>Sponsored.</aside><script>'
            "customElements.define('tide-note', class extends HTMLElement { constructor() { super();"
            " this.attachShadow({mode: 'open'}).innerHTML = '<aside>Caution: the ramp is steep.</aside>'; } });</script>",
    "none": '<template><main></main></template><h1>Releases</h1><aside><article><p>Latest release: <a href="/7.4">7.4</a></p></article></aside>'
            '<aside><p>Topics</p><a href="/a">Mooring and berths</a> <a href="/b">Tides and weather</a><span hidden>A hidden word on every topic of the list.</span></aside>',
    "form": '<aside>Sponsored.</aside><main><form><p>Moor at berth 4.</p><aside>Caution: the ramp is steep.</aside>'
            '<input name="parentNode"><input name="assignedSlot"><input name="getAttribute"></form></main>',
    "share": '<h1>Tides</h1><aside>Also: <a href="/a">Tides of July 4</a></aside><aside>Also: <a href="/b">Tides of July 14</a></aside>'
             '<aside><a href="/c">\u5165\u6e2f\u6642\u523b\u8868</a> <a href="/d">\u6f6e\u4f4d\u3068\u5929\u6c17</a></aside>'
             '<aside><a id="n4">Berth 4 is closed.</a></aside>',
    "slot": '<h1>Berths</h1><tide-topics><a href="/a">Mooring and berths</a> <a href="/b">Tides and weather</a> <a href="/c">Harbour dues</a></tide-topics><script>'
            "customElements.define('tide-topics', class extends HTMLElement { constructor() { super();"
            " this.attachShadow({mode: 'open'}).innerHTML = '<aside><p>More</p><slot></slot></aside>'; } });</script>",
    "shell": '<aside>Berth 4 is closed. <a href="/a">Why</a> <a href="/b">When</a></aside><div id="root">Loading</div><script type=" Text/JavaScript ">/* The page never comes. */</script>',
    "bare": '<aside>Berth 4 is closed. <a href="/a">Why</a> <a href="/b">Till</a> <a href="/c">Next</a></aside><div id="root"></div><script>/* Nor here. */</script>',
    "built": '<aside>Berth 4 is closed.</aside><div id="root"></div><script>'
             "document.getElementById('root').textContent = 'High water at noon. '.repeat(30);</script>",
    "linked": '<aside>Berth 4 is closed.</aside><p><a href="/a">Tides</a> <a href="/b">Berths</a> <a href="/c">Dues</a></p><script>/* Short, and there. */</script>',
    "data": '<aside>Berth 4 is closed.</aside><p>Tides</p><script type="application/json">{"berth": 4}</script>',
    "module": '<aside>Berth 4 is closed.</aside><div id="root">Loading</div><script type="module">/* Nor here. */</script>',
    # 395 bytes and 407 bytes beside the note.
    "short": '<aside>Berth 4 is closed.</aside><p>%s</p><script>/* All there. */</script>' % ("High water. " * 33),
    "long": '<aside>Berth 4 is closed.</aside><p>%s</p><script>/* All there. */</script>' % ("High water. " * 34),
}

# A form whose controls have the names of its own properties. The engine answers with the control
# where a script asks the form for one of them.
NAMES = """<!DOCTYPE html>
<html><head><title>Crossings</title></head>
<body><h1>Book a crossing</h1>
Dover to Calais<form>Two sailings a day.%s</form>Back to the <a href="/next.html">timetable</a>.</body></html>
""" % "".join('<input name="%s">' % n for n in ("hidden", "nodeType", "localName", "childNodes", "shadowRoot", "getAttribute"))

# Text with half of a surrogate pair in it, in every place the engine passes a page's strings on.
HALVES = """<!DOCTYPE html>
<html><head><title>Halves</title></head>
<body><p id="p"></p><a id="a" href="/next.html"></a>
<script>
document.title = 'Halves \\ud83d\\n' + 'and more '.repeat(60);
document.getElementById('p').textContent = 'before \\ud83d after';
document.getElementById('a').textContent = 'Next \\ude00';
alert('stop \\ud83d');
</script></body></html>
"""

# A tree deeper than the reader walks. It is kept well inside what the engine lays out: a few
# hundred levels further down, the engine fails on the page by itself.
DEEP = """<!DOCTYPE html>
<html><head><title>Deep</title></head>
<body><p>Above the deep part.</p><div id="top"></div><p>Below the deep part.</p>
<script>
let at = document.getElementById('top');
for (let i = 0; i < 1200; i++) { const d = document.createElement('div'); at.appendChild(d); at = d; }
at.textContent = 'At the bottom.';
</script></body></html>
"""

PAGES = {
    **{"/asides/%s.html" % k: ("text/html; charset=utf-8", "<!DOCTYPE html><html><head><title>Asides</title></head><body>%s</body></html>" % v) for k, v in ASIDES.items()},
    "/cells.html": ("text/html", CELLS),
    "/unseen.html": ("text/html", UNSEEN),
    "/names.html": ("text/html", NAMES),
    "/halves.html": ("text/html", HALVES),
    "/deep.html": ("text/html", DEEP),
    "/jsprivate.html": ("text/html", "<!DOCTYPE html><title>Moving</title><p>Before.</p><script>location.replace('http://10.255.255.1/secret');</script>"),
    "/metaprivate.html": ("text/html", "<!DOCTYPE html><title>Moving</title><meta http-equiv='refresh' content='0;url=http://169.254.169.254/latest/meta-data/'><p>Before.</p>"),
    "/jsblank.html": ("text/html", "<!DOCTYPE html><title>Moving</title><p>Before.</p><script>location.replace('about:blank');</script>"),
    "/jsblob.html": ("text/html", "<!DOCTYPE html><title>Moving</title><p>Before.</p><script>location.replace(URL.createObjectURL(new Blob(['<p>Made up.</p>'], {type: 'text/html'})));</script>"),
    "/numbers.json": ("application/json", "[" + "1," * 30000 + "1]"),
    "/static.html": ("text/html; charset=utf-8", STATIC),
    "/app.html": ("text/html; charset=utf-8", APP),
    "/app.js": ("text/javascript", APP_JS),
    "/api/items.json": ("application/json", json.dumps(ITEMS)),
    "/worker.html": ("text/html", WORKER),
    "/shadow.html": ("text/html", SHADOW),
    "/late.html": ("text/html", LATE),
    "/timer.html": ("text/html", TIMER),
    "/api/notice.json": ("application/json", json.dumps({"text": "The slipway is closed on Monday."})),
    "/timerslow.html": ("text/html", TIMER_SLOW),
    "/chain.html": ("text/html", CHAIN),
    "/timers.html": ("text/html", TIMERS),
    "/timernever.html": ("text/html", TIMER_NEVER),
    # Loads itself again at once, for as long as it is let; from a timer the driver counts; only
    # the first time; and around the moment it is read.
    "/reload.html": ("text/html", RELOAD % "setTimeout(again, 50);"),
    "/reloadslow.html": ("text/html", RELOAD % "setTimeout(again, 1500);"),
    "/reloadonce.html": ("text/html", RELOAD % "if (load === 1) again();"),
    "/reloadlate.html": ("text/html", RELOAD % "addEventListener('load', () => setInterval(again, Number(location.search.slice(1))));"),
    # Loads itself again from such a timer for a reason: it has changed its cookies, it has shown
    # nothing yet, or what it is for comes with the second load. The last asks when the time to go
    # quiet is over: until then a page is held for the element that is waited for, as well.
    "/reloadcookie.html": ("text/html", RELOAD % "setTimeout(() => { document.cookie = 'load=' + load; again(); }, 1500);"),
    "/reloadblank.html": ("text/html", "<!DOCTYPE html><title>Blank</title><script>if (sessionStorage.seen) document.write('<p>Tide report.</p>'); sessionStorage.seen = 1; setTimeout(() => location.reload(), 1500);</script>"),
    "/reloadready.html": ("text/html", RELOAD % "if (load > 1) document.write('<p id=ready>Ready.</p>'); setTimeout(again, 3500);"),
    # Loads itself again at the address it put in place of its own; before it has loaded, where
    # the engine leaves off reading it; and as often as it can, which leaves the engine little time
    # to answer anything else.
    "/reloadview.html": ("text/html", RELOAD % "history.replaceState({}, '', '?view=1'); setTimeout(again, 1500);"),
    "/reloadearly.html": ("text/html", RELOAD % "again();"),
    # Loads itself again as it has been parsed, before the load event; and from a timer, after a
    # form it posted brought no document.
    "/reloadparsed.html": ("text/html", RELOAD % "addEventListener('DOMContentLoaded', again);"),
    "/reloadform.html": ("text/html", RELOAD % "document.write('<form method=post action=/none></form>'); addEventListener('load', () => document.forms[0].submit()); setTimeout(again, 1500);"),
    # Three that change their cookies and ask for themselves without end. The first does so every
    # millisecond until it is left, the second at the end of 100 ms of work each time, and the last
    # every 100 ms from the start, while its answers take longer.
    "/reloadeager.html": ("text/html", RELOAD % "if (load === 1) setTimeout(() => { document.cookie = 'load=1'; setInterval(again, 1); }, 1500);"),
    "/reloadbusy.html": ("text/html", RELOAD % "setTimeout(() => setInterval(() => { const t = performance.now(); while (performance.now() - t < 100); document.cookie = 'now=' + t; again(); }, 1), 1500);"),
    "/reloadlost.html": ("text/html", RELOAD % "setInterval(() => { document.cookie = 'now=' + performance.now(); again(); }, 100);"),
    "/reloadoften.html": ("text/html", RELOAD % "setTimeout(() => {}, 2000); setTimeout(() => setInterval(() => { again(); const t = performance.now(); while (performance.now() - t < 60); }, 50), 900);"),
    # Sends its frame to a new address each time, and two pages that send it to each other.
    "/onward.html": ("text/html", "<!DOCTYPE html><title>Onward</title><p>Please wait.</p><script>location.replace('/onward.html?' + (Number(location.search.slice(1)) + 1));</script>"),
    "/there.html": ("text/html", "<!DOCTYPE html><title>There</title><p>Please wait.</p><script>location.replace('/back.html');</script>"),
    "/back.html": ("text/html", "<!DOCTYPE html><title>Back</title><p>Please wait.</p><script>location.replace('/there.html');</script>"),
    "/ticker.html": ("text/html", "<!DOCTYPE html><title>Ticker</title><p>Ticker page.</p><p id='t'>0</p><script>let t = 0; setInterval(() => { document.getElementById('t').textContent = String(++t); }, 200);</script>"),
    "/cross.js": ("text/javascript", "document.write('<p>Cross-host script ran.</p>');"),
    "/sw.js": ("text/javascript", SW_JS),
    # Loads itself again as its own service worker takes over, which then answers for it.
    "/ownworker.html": ("text/html", "<!DOCTYPE html><title>Worker</title><p>Please wait.</p><script>navigator.serviceWorker.addEventListener('controllerchange', () => location.reload()); navigator.serviceWorker.register('/ownworker.js');</script>"),
    "/ownworker.js": ("text/javascript", OWN_WORKER_JS),
    "/dialog.html": ("text/html", "<!DOCTYPE html><title>Dialog</title><p>Before the dialog.</p><script>alert('stop'); confirm('sure?'); document.write('<p>After the dialog.</p>');</script>"),
    "/poll.html": ("text/html", "<!DOCTYPE html><title>Poll</title><p>Polling page.</p><script>setInterval(() => fetch('/api/items.json?' + Date.now()), 100);</script>"),
    "/jsmove.html": ("text/html", "<!DOCTYPE html><title>Moving</title><script>location.replace('/static.html');</script>"),
    "/jsmissing.html": ("text/html", "<!DOCTYPE html><title>Moving</title><script>location.replace('/missing');</script>"),
    # Sends its frame to a page that is slow to answer; at a moment the address names, to a page
    # that sets a timer some time after it was loaded; and, after a timer of its own has run, to
    # one that brings its text from a timer.
    "/slowmove.html": ("text/html", "<!DOCTYPE html><title>Moving</title><p>Before.</p><script>setTimeout(() => location.replace('/slow.html'), 100);</script>"),
    "/closemove.html": ("text/html", "<!DOCTYPE html><title>Moving</title><p>Before.</p><script>addEventListener('load', () => setInterval(() => location.replace('/starting.html'), Number(location.search.slice(1))));</script>"),
    "/stopover.html": ("text/html", "<!DOCTYPE html><title>Moving</title><meta http-equiv='refresh' content='2;url=/timer.html'><p>Before.</p><script>setTimeout(() => {}, 600);</script>"),
    # Goes to another page once, which goes back to it.
    "/forth.html": ("text/html", "<!DOCTYPE html><title>Forth</title><p>Tide report.</p><script>if (!sessionStorage.went) { sessionStorage.went = 1; setTimeout(() => { location.href = '/return.html'; }, 50); }</script>"),
    "/return.html": ("text/html", "<!DOCTYPE html><title>Back</title><p>Before.</p><script>setTimeout(() => history.back(), 50);</script>"),
    # Writes itself anew for as long as it is shown. The engine reports a load each time.
    "/anew.html": ("text/html", "<!DOCTYPE html><title>Anew</title><p>Before.</p><script>setInterval(() => { document.open(); document.write('<p>Tide report.</p>'); document.close(); }, 300);</script>"),
    # Posts a form to its own address, and has a form by the name of what looks for a selector.
    "/form.html": ("text/html", "<!DOCTYPE html><title>Form</title><p>Before.</p><form method='post'></form><script>setTimeout(() => document.forms[0].submit(), 1500);</script>"),
    # Adds a frame once it has loaded, whose document is slow to come and goes on to another.
    "/framed.html": ("text/html", "<!DOCTYPE html><title>Framed</title><p>Tide report.</p><script>addEventListener('load', () => setTimeout(() => { const f = document.createElement('iframe'); f.src = '/slowmove.html'; document.body.append(f); }, 100));</script>"),
    # Has two frames that load themselves again, one before it has loaded and one after.
    "/frames.html": ("text/html", "<!DOCTYPE html><title>Frames</title><p>Tide report.</p><iframe src='/reloadearly.html'></iframe><iframe src='/reload.html'></iframe>"),
    # Goes to another page while the request for its icon is open.
    "/leaving.html": ("text/html", "<!DOCTYPE html><title>Leaving</title><link rel='icon' href='/slow.ico'><p>Before.</p><script>addEventListener('load', () => setTimeout(() => location.replace('/static.html'), 300));</script>"),
    # Starts a worker after as many milliseconds as the address says. The page has its text from
    # the worker a second later.
    "/workertext.html": ("text/html", "<!DOCTYPE html><title>Worker</title><p>Tide report.</p><script>setTimeout(() => { new Worker('/workertext.js').onmessage = e => { const p = document.createElement('p'); p.textContent = e.data; document.body.append(p); }; }, Number(location.search.slice(1)));</script>"),
    "/workertext.js": ("text/javascript", "setTimeout(() => postMessage('Strong tides until Friday.'), 1000);\n"),
    # Names an address to be loaded ahead of a visit, in both of the ways there are.
    "/ahead.html": ("text/html", "<!DOCTYPE html><title>Ahead</title><p>Tide report.</p><script type='speculationrules'>{\"prefetch\": [{\"source\": \"list\", \"urls\": [\"/ahead/fetched.html\"], \"eagerness\": \"immediate\"}], \"prerender\": [{\"source\": \"list\", \"urls\": [\"/ahead/rendered.html\"], \"eagerness\": \"immediate\"}]}</script>"),
    # Keeps its scripts busy for 3 s from its load on, with the element in place.
    "/busystart.html": ("text/html", "<!DOCTYPE html><title>Busy</title><p id='notice'>Tide report.</p><script>addEventListener('load', () => setTimeout(() => { const t = performance.now(); while (performance.now() - t < 3000); }));</script>"),
    # Asks for the page proper as it has loaded, and writes it over itself. The page proper asks
    # for its text as it starts.
    "/shell.html": ("text/html", "<!DOCTYPE html><title>Shell</title><p>Before.</p><script>addEventListener('load', () => fetch('/proper.html').then(r => r.text()).then(t => { document.open(); document.write(t); document.close(); }));</script>"),
    "/named.html": ("text/html", "<!DOCTYPE html><title>Named</title><p id='notice'>Tide report.</p><form name='querySelector'></form>"),
    "/timermove.html": ("text/html", "<!DOCTYPE html><title>Moving</title><p>Before.</p><script>setTimeout(() => location.replace('/static.html'), 1000);</script>"),
    "/img.html": ("text/html", "<!DOCTYPE html><title>Images</title><style>@font-face{font-family:f;src:url(/font.woff2)} p{font-family:f}</style><p>Text beside an image.</p><img src='/pixel.png'><video src='/clip.mp4'></video>"),
    "/data.json": ("application/json", '{"b":[1,2],"a":"x"}'),
    "/feed.xml": ("application/xml", '<?xml version="1.0"?><rss version="2.0"><channel><title>Feed</title></channel></rss>'),
    "/big.html": ("text/html", "<!DOCTYPE html><title>Big</title><p>" + ("tide " * 60000) + "</p>"),
    "/unicode.html": ("text/html; charset=utf-8", "<!DOCTYPE html><title>Tid\u00e9</title><p>" + ("\u6f6e\u6c50\u8868 " * 400) + "</p>"),
}

# Pages the engine may keep as they are left, to show them again when a script goes back; and one
# that comes with a cookie.
HEADERS = {
    "/forth.html": {"Cache-Control": "no-cache"},
    "/return.html": {"Cache-Control": "no-cache"},
    "/reloadslow.html": {"Set-Cookie": "visit=1"},
}

REFUSALS = {
    "/missing": (404, "<!DOCTYPE html><title>Not found</title><h1>Not here</h1>", {}),
    "/empty404": (404, "", {}),
    "/forbidden": (403, "<!DOCTYPE html><title>Forbidden</title><h1>Access denied</h1><p>Enable JavaScript to continue.</p>", {}),
    "/refusedtimer": (403, "<!DOCTYPE html><title>Forbidden</title><h1>Access denied</h1><script>setTimeout(() => location.replace('/static.html'), 4000);</script>", {}),
    "/busy": (429, "<!DOCTYPE html><title>Busy</title><h1>Slow down</h1>", {"Retry-After": "7"}),
    "/error": (500, "<!DOCTYPE html><title>Error</title><h1>Server error</h1>", {}),
}

REDIRECTS = {
    "/redirect": "/static.html",
    "/toreload": "/reload.html",
    "/toprivate": "http://10.255.255.1/secret",
    "/tometadata": "http://169.254.169.254/latest/meta-data/",
    "/tofile": "file:///etc/hosts",
}


class Site(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def send(self, status, ctype, body, headers=None):
        raw = body.encode("utf-8") if isinstance(body, str) else body
        self.send_response(status)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(raw)))
        for k, v in {"Cache-Control": "no-store", **(headers or {})}.items():
            self.send_header(k, v)
        self.end_headers()
        self.wfile.write(raw)

    def count(self, path):
        """Notes a request for a path, and returns the user agent it named."""
        agent = self.headers.get("User-Agent", "")
        with LOCK:
            HITS[path] = HITS.get(path, 0) + 1
            AGENTS[agent] = AGENTS.get(agent, 0) + 1
        return agent

    def do_POST(self):
        self.rfile.read(int(self.headers.get("Content-Length") or 0))
        self.count(self.path)
        if self.path == "/none":
            return self.send(204, "text/html", "")
        self.send(200, "text/html", "<!DOCTYPE html><title>Posted</title><p>Tide report.</p>")

    def do_GET(self):
        path = self.path.split("?", 1)[0]
        if path == "/__hits":
            with LOCK:
                state = {"paths": dict(HITS), "agents": dict(AGENTS), "canary_connections": CANARY["connections"]}
            return self.send(200, "application/json", json.dumps(state))
        agent = self.count(path)
        if path == "/reloadlost.html" and "now=" in self.headers.get("Cookie", ""):
            time.sleep(0.4)
        if path in PAGES:
            ctype, body = PAGES[path]
            return self.send(200, ctype, body, HEADERS.get(path))
        if path == "/zone.html":
            # A first visit is sent to the same address with a cookie. The page then notes the
            # reader's time zone in another one and loads itself again.
            cookies = self.headers.get("Cookie", "")
            if "visit=" not in cookies:
                return self.send(302, "text/html", "", {"Location": path, "Set-Cookie": "visit=1"})
            if "zone=" not in cookies:
                return self.send(200, "text/html", "<!DOCTYPE html><title>Zone</title><p>Before.</p><script>document.cookie = 'zone=' + new Date().getTimezoneOffset(); addEventListener('load', () => location.reload());</script>")
            return self.send(200, "text/html", "<!DOCTYPE html><title>Zone</title><p>Tide report.</p>")
        if path == "/slow.html":
            time.sleep(2.5)
            return self.send(200, "text/html", "<!DOCTYPE html><title>Slow</title><p>Tide report.</p>")
        if path == "/slow.ico":
            time.sleep(2.5)
            return self.send(404, "text/plain", "")
        if path == "/proper.html":
            time.sleep(1.5)
            return self.send(200, "text/html", "<!DOCTYPE html><title>Proper</title><h1>Tide warning</h1><script>fetch('/api/slow.json?2.0').then(r => r.json()).then(d => document.body.append(d.text));</script>")
        if path == "/starting.html":
            # An application that starts once its first request is answered, and then sets a timer.
            time.sleep(0.3)
            return self.send(200, "text/html", "<!DOCTYPE html><title>Starting</title><p>Early text.</p><script>fetch('/api/items.json').then(r => r.json()).then(() => setTimeout(() => { const p = document.createElement('p'); p.textContent = 'Late text.'; document.body.appendChild(p); }, 1500));</script>")
        if path == "/api/slow.json":
            time.sleep(float(self.path.partition("?")[2] or 2.6))
            return self.send(200, "application/json", json.dumps({"text": "Strong tides until Friday."}))
        if path == "/api/never.json":
            # Past the 10 s the driver waits at most. By then the browser is gone.
            time.sleep(14)
            return self.send(200, "application/json", "{}")
        if path == "/whoami.html":
            return self.send(200, "text/html", WHOAMI % html.escape(agent))
        if path == "/whoami.txt":
            return self.send(200, "text/plain", agent)
        if path == "/worker.js":
            return self.send(200, "text/javascript", WORKER_JS % {"canary": PORTS["canary"]})
        if path == "/escape.html":
            return self.send(200, "text/html", ESCAPE % {"canary": PORTS["canary"]})
        if path == "/cross.html":
            return self.send(200, "text/html", CROSS % {"site": PORTS["site"]})
        if path == "/jsdead.html":
            # The page sends its frame to a port nothing listens on.
            body = "<!DOCTYPE html><title>Moving</title><p>Before.</p><script>location.replace('http://127.0.0.1:%d/gone');</script>"
            return self.send(200, "text/html", body % PORTS["dead"])
        if path in REFUSALS:
            status, body, headers = REFUSALS[path]
            return self.send(status, "text/html", body, headers)
        if path in REDIRECTS:
            return self.send(302, "text/html", "", {"Location": REDIRECTS[path]})
        if path == "/paper.pdf":
            return self.send(200, "application/pdf", b"%PDF-1.4\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n")
        if path == "/pixel.png":
            return self.send(200, "image/png", b"\x89PNG\r\n\x1a\n")
        return self.send(404, "text/html", "<!DOCTYPE html><title>Not found</title><h1>Not here</h1>")


class Server(http.server.ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def handle_error(self, request, client_address):
        # A browser that is ended while it has a request out resets the connection. That is no
        # fault of the site, and is kept out of a gate's output.
        if isinstance(sys.exc_info()[1], ConnectionError):
            return
        super().handle_error(request, client_address)


def canary(sock):
    while True:
        conn, _ = sock.accept()
        with LOCK:
            CANARY["connections"] += 1
        try:
            conn.settimeout(2)
            conn.recv(4096)
            conn.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\nok")
        except OSError:
            pass
        finally:
            conn.close()


def main():
    state_file = sys.argv[1]
    site = Server(("127.0.0.1", 0), Site)
    # The canary listens on every loopback spelling the browser might try for "localhost".
    listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    listener.bind(("127.0.0.1", 0))
    listener.listen(64)
    PORTS["site"] = site.server_address[1]
    PORTS["canary"] = listener.getsockname()[1]
    # A port nothing listens on: bound once so the system does not hand it out again soon.
    dead = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    dead.bind(("127.0.0.1", 0))
    PORTS["dead"] = dead.getsockname()[1]
    dead.close()
    threading.Thread(target=canary, args=(listener,), daemon=True).start()
    with open(state_file, "w") as f:
        json.dump(PORTS, f)
    site.serve_forever()


if __name__ == "__main__":
    main()
