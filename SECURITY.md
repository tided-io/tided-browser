# Security Policy

## Reporting a vulnerability

`tided-browser` is maintained by `@veronaimars`. Report a security issue privately through the
repository's **Security** tab ("Report a vulnerability"). Please do not post exploit details in
a public issue.

Worth a private report: a way for a page to make the browser reach a private, local or
link-local address; a connection that goes around the driver's proxy; a host reached that no
request of the page named; a browser or profile left behind after a fetch; content of one fetch
visible to the next; a byte limit that does not hold.

## What the driver enforces

- **One route out.** The browser's only route is a SOCKS5 proxy the driver runs for the fetch.
  It connects to a host only when a held request of the page named it and to an address only
  when the address is public (`docs/DESIGN.md` §5.2, §5.3).
- **Fail closed.** A page counts as read only when the proxy recorded a connection to the
  requested host.
- **No debugging port.** The browser is driven over two pipes.
- **Nothing kept.** One fetch is one browser and one profile directory, removed by a supervisor
  when the driver ends for any reason.
- **Page text is data.** The driver returns it as content; the keeper frames it as untrusted on
  every read.

## What it does not enforce

The driver is not a jail for the browser. The engine's own sandbox stays on, but the browser
runs with the rights of the user who runs the keeper. Reading pages you have reason to distrust
is safer under a separate user or in a container.
