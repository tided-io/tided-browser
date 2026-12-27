<!-- markframe:start -->
<p align="center">
  <picture><source media="(prefers-color-scheme: dark)" srcset="./brand/readme/hero.svg"/><source media="(prefers-color-scheme: light)" srcset="./brand/readme/hero-light.svg"/><img src="./brand/readme/hero.svg" width="100%" alt="tided-browser — Read one page. Reach nothing private."/></picture>
</p>

<p align="center">
  <a href="#quick-start"><picture><source media="(prefers-color-scheme: dark)" srcset="./brand/readme/nav-quick-start.svg"/><source media="(prefers-color-scheme: light)" srcset="./brand/readme/nav-quick-start-light.svg"/><img src="./brand/readme/nav-quick-start.svg" alt="Quick Start"/></picture></a>&nbsp;
  <a href="#what-comes-back"><picture><source media="(prefers-color-scheme: dark)" srcset="./brand/readme/nav-what-comes-back.svg"/><source media="(prefers-color-scheme: light)" srcset="./brand/readme/nav-what-comes-back-light.svg"/><img src="./brand/readme/nav-what-comes-back.svg" alt="What Comes Back"/></picture></a>&nbsp;
  <a href="#what-it-will-not-do"><picture><source media="(prefers-color-scheme: dark)" srcset="./brand/readme/nav-what-it-will-not-do.svg"/><source media="(prefers-color-scheme: light)" srcset="./brand/readme/nav-what-it-will-not-do-light.svg"/><img src="./brand/readme/nav-what-it-will-not-do.svg" alt="What It Will Not Do"/></picture></a>&nbsp;
  <a href="./docs/DESIGN.md"><picture><source media="(prefers-color-scheme: dark)" srcset="./brand/readme/nav-design.svg"/><source media="(prefers-color-scheme: light)" srcset="./brand/readme/nav-design-light.svg"/><img src="./brand/readme/nav-design.svg" alt="Design"/></picture></a>&nbsp;
  <a href="./docs/user/limitations.md"><picture><source media="(prefers-color-scheme: dark)" srcset="./brand/readme/nav-limits.svg"/><source media="(prefers-color-scheme: light)" srcset="./brand/readme/nav-limits-light.svg"/><img src="./brand/readme/nav-limits.svg" alt="Limits"/></picture></a>&nbsp;
  <a href="https://github.com/tided-io/tided"><picture><source media="(prefers-color-scheme: dark)" srcset="./brand/readme/nav-tided-io-tided.svg"/><source media="(prefers-color-scheme: light)" srcset="./brand/readme/nav-tided-io-tided-light.svg"/><img src="./brand/readme/nav-tided-io-tided.svg" alt="tided-io/tided"/></picture></a>
</p>

<p align="center">
  <a href="./docs/user/quickstart.md"><picture><source media="(prefers-color-scheme: dark)" srcset="./brand/readme/card-quickstart.svg"/><source media="(prefers-color-scheme: light)" srcset="./brand/readme/card-quickstart-light.svg"/><img src="./brand/readme/card-quickstart.svg" width="48.8%" alt="Quick Start"/></picture></a>&nbsp;
  <a href="./docs/user/contract.md"><picture><source media="(prefers-color-scheme: dark)" srcset="./brand/readme/card-contract.svg"/><source media="(prefers-color-scheme: light)" srcset="./brand/readme/card-contract-light.svg"/><img src="./brand/readme/card-contract.svg" width="48.8%" alt="Request and Answer"/></picture></a>
  <br/>
  <a href="./docs/DESIGN.md"><picture><source media="(prefers-color-scheme: dark)" srcset="./brand/readme/card-design.svg"/><source media="(prefers-color-scheme: light)" srcset="./brand/readme/card-design-light.svg"/><img src="./brand/readme/card-design.svg" width="48.8%" alt="Design"/></picture></a>&nbsp;
  <a href="./SECURITY.md"><picture><source media="(prefers-color-scheme: dark)" srcset="./brand/readme/card-security.svg"/><source media="(prefers-color-scheme: light)" srcset="./brand/readme/card-security-light.svg"/><img src="./brand/readme/card-security.svg" width="48.8%" alt="Security"/></picture></a>
</p>

---
<!-- markframe:end -->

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

<!-- markframe:block:guard-flow:start -->
<p align="center">
  <picture><source media="(prefers-color-scheme: dark)" srcset="./brand/readme/diagram-guard-flow.svg"/><source media="(prefers-color-scheme: light)" srcset="./brand/readme/diagram-guard-flow-light.svg"/><img src="./brand/readme/diagram-guard-flow.svg" width="100%" alt="ONE FETCH, IN ORDER -- KEEPER → DRIVER → GUARD → SITE"/></picture>
</p>
<!-- markframe:block:guard-flow:end -->

Status: M0, built and checked on macOS with Chrome. Linux is next ([ROADMAP.md](ROADMAP.md)).
Licence: [Apache-2.0](LICENSE).

<!-- markframe:block:sec-quickstart:start -->
<a id="quick-start"></a>
<p align="center">
  <picture><source media="(prefers-color-scheme: dark)" srcset="./brand/readme/section-sec-quickstart.svg"/><source media="(prefers-color-scheme: light)" srcset="./brand/readme/section-sec-quickstart-light.svg"/><img src="./brand/readme/section-sec-quickstart.svg" width="100%" alt="01 -- Quick Start"/></picture>
</p>
<!-- markframe:block:sec-quickstart:end -->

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
the rest (it reads `robots.txt` and paces the site before it starts any driver). Use a keeper
at `v0.1.0-rc.2` or later ([`tided-io/tided`](https://github.com/tided-io/tided)): the first
release candidate starts an external driver without that check.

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

<!-- markframe:block:sec-returns:start -->
<a id="what-comes-back"></a>
<p align="center">
  <picture><source media="(prefers-color-scheme: dark)" srcset="./brand/readme/section-sec-returns.svg"/><source media="(prefers-color-scheme: light)" srcset="./brand/readme/section-sec-returns-light.svg"/><img src="./brand/readme/section-sec-returns.svg" width="100%" alt="02 -- What Comes Back"/></picture>
</p>
<!-- markframe:block:sec-returns:end -->

<!-- markframe:block:returns-table:start -->
<p align="center">
  <picture><source media="(prefers-color-scheme: dark)" srcset="./brand/readme/table-returns-table.svg"/><source media="(prefers-color-scheme: light)" srcset="./brand/readme/table-returns-table-light.svg"/><img src="./brand/readme/table-returns-table.svg" width="100%" alt="TABLE 1 — WHAT ONE FETCH GIVES BACK, BY WHAT WAS ASKED FOR"/></picture>
</p>

<details>
<summary>Copy as Markdown</summary>

| You ask for | You get |
| :--- | :--- |
| **nothing special** | index: the page as text (headings as # lines, list items as - lines, table rows one line each) |
| **capture = "package"** | a manifest plus text, rendered HTML, links, outline and JSON (text.txt · raw.html · links.txt · outline.txt · data-NN.json) |
| **a page the site refuses** | the site's status (403, 404, 429 …) and no content (the keeper says what to do next) |
| **a page that leads somewhere private** | redirect_refused (nothing was connected) |

<sub>TABLE 1 — WHAT ONE FETCH GIVES BACK, BY WHAT WAS ASKED FOR</sub>

</details>
<!-- markframe:block:returns-table:end -->

In the text, headings are `#` lines, list items `- ` lines and table rows one line each;
navigation, footers, scripts and hidden parts are left out. In a package, `raw.html` is the
rendered HTML, `links.txt` has one link per line, `outline.txt` is the accessibility tree and
`data-NN.json` is the JSON the page loaded.

Two reads of an unchanged page give the same bytes, so the keeper stores one version.

<!-- markframe:block:sec-limits:start -->
<a id="what-it-will-not-do"></a>
<p align="center">
  <picture><source media="(prefers-color-scheme: dark)" srcset="./brand/readme/section-sec-limits.svg"/><source media="(prefers-color-scheme: light)" srcset="./brand/readme/section-sec-limits-light.svg"/><img src="./brand/readme/section-sec-limits.svg" width="100%" alt="03 -- What It Will Not Do"/></picture>
</p>
<!-- markframe:block:sec-limits:end -->

<!-- markframe:block:no-workaround:start -->
<p align="center">
  <a href="./docs/user/limitations.md">
    <picture><source media="(prefers-color-scheme: dark)" srcset="./brand/readme/callout-no-workaround.svg"/><source media="(prefers-color-scheme: light)" srcset="./brand/readme/callout-no-workaround-light.svg"/><img src="./brand/readme/callout-no-workaround.svg" width="100%" alt="IMPORTANT: It works around no refusal"/></picture>
  </a>
</p>
<!-- markframe:block:no-workaround:end -->

It names itself to every site as `TIDED/0.1 (+https://tided.io/bot)`, disguises nothing about the
browser, solves no challenge, retries nothing and sends no credentials. It
takes no screenshots (`tided-driver-cdp` and `tided-driver-playwright` in
[`tided-plugins`](https://github.com/tided-io/tided-plugins) do). It reads one address per run.
[docs/user/limitations.md](docs/user/limitations.md) has the full list.

<!-- markframe:block:sec-documents:start -->
<a id="documents"></a>
<p align="center">
  <picture><source media="(prefers-color-scheme: dark)" srcset="./brand/readme/section-sec-documents.svg"/><source media="(prefers-color-scheme: light)" srcset="./brand/readme/section-sec-documents-light.svg"/><img src="./brand/readme/section-sec-documents.svg" width="100%" alt="04 -- Documents"/></picture>
</p>
<!-- markframe:block:sec-documents:end -->

- [docs/user/](docs/user/README.md): quick start, the request and answer reference, limits.
- [docs/DESIGN.md](docs/DESIGN.md): how it works and what was measured.
- [docs/PHASES.md](docs/PHASES.md) and [ROADMAP.md](ROADMAP.md): what is done and what is next.
- [CONTRIBUTING.md](CONTRIBUTING.md): the local gate, `sh hack/ci.sh`, and how to send a change.
- [SECURITY.md](SECURITY.md): how to report a way past the guard.

<!-- markframe:footer:start -->
---

<div align="center">

<sub>Built with [markframe](https://github.com/grassclaw/markframe)</sub>

</div>
<!-- markframe:footer:end -->
