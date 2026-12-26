# tided-browser

`tided-driver-browser` reads one web page with a real browser engine and gives back what a model
reads: the text with its headings, lists and tables, and on request the structure of the page
and the JSON it loaded. It is a fetch driver for [TIDED](https://github.com/tided-io/tided), the
keeper that holds web sources current for agents, and it is the piece to add when a page is
built by script or serves a browser and nothing else.

The driver holds the browser on a short lead. Every connection the browser makes goes through a
proxy the driver runs for that one fetch, and reaches only a host a request of the page named
and only a public address. A page cannot send the engine to a router, a local service or a cloud
metadata address. When the fetch ends, by an answer, a signal or a kill, the browser and its
profile are gone.

Status: M0, built and checked on macOS with Chrome. Linux is next ([ROADMAP.md](ROADMAP.md)).
Licence: [Apache-2.0](LICENSE).

## Quick start

You need a Chromium-family browser (Chrome, Chromium, Edge or Brave), a
[Rust toolchain](https://www.rust-lang.org/tools/install), and Python 3 for the example's last
line.

```sh
git clone https://github.com/tided-io/tided-browser
cd tided-browser
cargo build --release

echo '{"source":"https://example.com/"}' | ./target/release/tided-driver-browser \
  | python3 -c 'import base64,json,sys; print(base64.b64decode(json.load(sys.stdin)["files"][0]["content"]).decode())'
```

That prints the text of the page. With a TIDED keeper, name the driver and let the keeper do
the rest (it reads `robots.txt` and paces the site before it starts any driver):

```sh
cargo install --path . --locked          # puts tided-driver-browser on PATH
tided fetch https://example.com/ -driver browser
```

For a source the keeper holds current, set the driver in `tided.toml`:

```toml
[[module]]
name = "prices"
source = "https://example.com/"
schedule = "1h"
driver = "browser"
```

[docs/user/quickstart.md](docs/user/quickstart.md) walks through each step and what you see.

## What comes back

| You ask for | You get |
|---|---|
| nothing special | `index`: the page as text. Headings are `#` lines, list items `- ` lines, table rows one line each. Navigation, footers, scripts and hidden parts are left out. |
| `capture = "package"` | A manifest plus `text.txt`, `raw.html` (the rendered HTML), `links.txt` (one link per line), `outline.txt` (the accessibility tree) and `data-NN.json` (the JSON the page loaded). |
| a page the site refuses | The site's status (403, 404, 429 …) and no content. The keeper says what to do next. |
| a page that leads somewhere private | `redirect_refused`, and nothing was connected. |

Two reads of an unchanged page give the same bytes, so the keeper stores one version.

## What it will not do

It changes no fingerprint, solves no challenge, retries nothing and sends no credentials. It
takes no screenshots (`tided-driver-cdp` and `tided-driver-playwright` in
[`tided-plugins`](https://github.com/tided-io/tided-plugins) do). It reads one address per run.
[docs/user/limitations.md](docs/user/limitations.md) has the full list.

## Documents

- [docs/user/](docs/user/README.md): quick start, the request and answer reference, limits.
- [docs/DESIGN.md](docs/DESIGN.md): how it works and what was measured.
- [docs/PHASES.md](docs/PHASES.md) and [ROADMAP.md](ROADMAP.md): what is done and what is next.
- [CONTRIBUTING.md](CONTRIBUTING.md): the local gate, `sh hack/ci.sh`, and how to send a change.
- [SECURITY.md](SECURITY.md): how to report a way past the guard.
