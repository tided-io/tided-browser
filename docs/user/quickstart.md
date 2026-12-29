# Quick start

This page takes you from a checkout to a page read through the TIDED keeper. Each step says
what you see when it worked.

## 1. What you need

- A Chromium-family browser: Chrome, Chromium, Edge or Brave. The driver finds it at its usual
  install path. To name one, set `TIDED_BROWSER` to its path.
- A [Rust toolchain](https://www.rust-lang.org/tools/install) to build.
- Python 3, used here to print an answer and by the gates.
- A [TIDED keeper](https://github.com/tided-io/tided) for steps 4 and 5.

The driver is checked on macOS with Chrome. Linux has not been run yet
([limitations.md](limitations.md)).

## 2. Build

```sh
git clone https://github.com/tided-io/tided-browser
cd tided-browser
cargo build --release
./target/release/tided-driver-browser --version
```

The last line prints `tided-driver-browser` and a version.

## 3. Read a page by hand

The driver takes one JSON request on standard input and writes one JSON answer on standard
output. File contents in the answer are base64.

```sh
echo '{"source":"https://example.com/"}' | ./target/release/tided-driver-browser \
  | python3 -c 'import base64,json,sys; print(base64.b64decode(json.load(sys.stdin)["files"][0]["content"]).decode())'
```

You see the text of the page. On standard error the driver prints one line, the trace of the
run: which browser it used, how the page settled, and every connection the browser asked for
with what became of it. Expect one `connected` line for the page's host and several
`unrequested` ones: those are the browser's own background connections, which the driver
refuses.

A refusal looks like this:

```sh
echo '{"source":"http://192.168.1.1/"}' | ./target/release/tided-driver-browser
```

```json
{"outcome":"failed_config","reason":"blocked_host","error":"192.168.1.1 is a private, link-local or reserved address"}
```

No browser was started for it.

## 4. Read a page through the keeper

Use a keeper at `v0.1.0-rc.2` or later ([`tided-io/tided`](https://github.com/tided-io/tided);
`brew install tided-io/tided/tided`). Its `robots.txt` check and pacing in front of a driver, and
the typed result below, arrived in that release.

Put the driver where the keeper finds it. Either install it on `PATH`:

```sh
cargo install --path . --locked
```

or point the keeper at the build:

```sh
export TIDED_DRIVER_BROWSER="$PWD/target/release/tided-driver-browser"
```

Then:

```sh
tided fetch https://example.com/ -driver browser
```

prints the page text, and with `-json` the typed result:

```json
{"final_url":"https://example.com/","content_type":"text/plain","raw_bytes":2374,"outcome":"fetched","status":200,"driver":"browser","next":"done"}
```

(The `files` field is left out here.) The keeper read `robots.txt` and paced the site before it
started the driver. A page the site refuses comes back with its status and the keeper's next
step, for example `"outcome":"failed_permanent","status":403,"reason":"forbidden","next":"stop"`.

`tided fetch <url> -auto` reads a page over plain HTTP first and starts a browser driver only when
that is not enough. A keeper newer than `v0.1.0-rc.2` starts this one before any other.

## 5. Keep a page current

In a directory with a `tided.toml`:

```toml
[project]
name = "demo"

[[module]]
name = "prices"
source = "https://example.com/"
schedule = "1h"
driver = "browser"
```

```sh
tided sync -once
tided read prices
```

`sync` reports `demo/prices: fetched, changed` the first time and `fetched, same` while the page
has not changed. `read` returns the stored text in the keeper's envelope.

Options a module can add:

| Key | Effect |
|---|---|
| `capture = "package"` | Stores the text, the rendered HTML, the links, the outline and the JSON the page loaded ([contract.md](contract.md)). |
| `render_wait = "8s"` | The one limit of the driver's wait after the page loads, 60 s at most. When absent the driver waits 3 s for a page that does not go quiet and up to 10 s for one that has put work off with a timer ([contract.md](contract.md#the-wait)). |
| `wait_selector = "#results"` | The driver waits for this element. A page that is not refused and does not have it when the wait ends fails as `timeout`, and the keeper reports it with `retry` as the next step. |
| `shape = "raw"` | Stores the rendered HTML in place of the text. |

## 6. Check your build

```sh
sh hack/ci.sh
```

runs the format check, the lints, the unit tests and the real-browser gate, and ends with
`==> [ci] GREEN`. Set `TIDED_BIN` to a keeper binary to include the keeper gate.
