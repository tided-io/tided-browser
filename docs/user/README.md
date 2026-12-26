# User documentation

`tided-driver-browser` is a fetch driver for [TIDED](https://github.com/tided-io/tided): the
keeper starts it when a module or a one-shot fetch names the driver `browser`, and it reads that
one page with a browser engine.

| Page | Read it when |
|---|---|
| [quickstart.md](quickstart.md) | You want to build the driver and read a first page, by hand and through the keeper. |
| [contract.md](contract.md) | You need the exact request fields, answer fields, failure reasons and files. |
| [limitations.md](limitations.md) | A page did not read as you expected, or you are deciding whether this driver fits. |

How it works inside, and what was measured, is in [../DESIGN.md](../DESIGN.md).
