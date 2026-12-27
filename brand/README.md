# Brand

## The name

The name is **TIDED**, in capitals, every time it appears in prose. Lowercase `tided` is for
what a computer reads, and only there: the repository slug (`tided-io/tided-browser`), the
binary (`tided-driver-browser`), file names and the domain (`tided.io`). In prose those are set
in code spans. `hack/brand.py` checks every tracked Markdown file, and `hack/check.sh` runs it
before every commit.

## The mark and the palette

The hammerhead is the mark of the TIDED program, shared with
[`tided-io/tided`](https://github.com/tided-io/tided): `hammerhead.svg` is the source and
`hammerhead-animated.svg` is the lockup the README header uses. `theme.json` holds the dark and
light palettes the README modules are drawn in.

## README modules

`brand/readme/` holds the self-hosted SVG modules of the [README](../README.md): the header,
the navigation, the cards, the section banners, the flow diagram, the table and the callout,
each in a dark and a light version. They are rendered from
[`readme/spec.json`](readme/spec.json) with
[markframe](https://github.com/grassclaw/markframe) 0.2.0. The README's sentences, commands and
links stay plain Markdown; only the blocks between `markframe` comment markers belong to the
renderer.

To change a module, edit `readme/spec.json` and render from the repository root:

```sh
markframe brand/readme/spec.json -o ./brand/readme --asset-prefix ./brand/readme \
  --update-readme README.md --check --clean --check-links --check-contrast --warn-mobile
```

To check that the modules and the README still match the spec, without writing anything:

```sh
markframe brand/readme/spec.json -o ./brand/readme --asset-prefix ./brand/readme \
  --update-readme README.md --verify --check-links --check-contrast
```

A module states only what the README, [docs/DESIGN.md](../docs/DESIGN.md) or
[docs/user/](../docs/user/README.md) already says.
