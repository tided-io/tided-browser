//! tided-driver-browser reads one web page with a browser engine for the TIDED keeper.
//!
//! The keeper starts it once per fetch, writes one JSON request on its standard input and reads
//! one JSON answer from its standard output. The driver starts a browser that belongs to this
//! fetch alone, lets it reach the network only through a proxy of its own that refuses private
//! addresses, reads the page once it has loaded and gone quiet, and answers with the page as
//! text. It always answers, and it leaves no browser and no profile behind.

mod browser;
mod cdp;
mod contract;
mod guard;
mod proxy;
mod session;
mod shape;

use contract::{Request, Response, CONFIG, PERMANENT, RETRYABLE};
use guard::{Denied, Policy};
use proxy::{Outcome, Proxy};
use serde::Serialize;
use session::Failure;
use shape::Unfit;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const USAGE: &str =
    "tided-driver-browser reads one web page with a browser engine for the TIDED keeper.

usage:
  tided-driver-browser [fetch-worker] < request.json > answer.json
  tided-driver-browser --version

The request and the answer are the keeper's driver contract: see docs/user/contract.md.
The keeper finds this program as tided-driver-browser on PATH, or at the path in
TIDED_DRIVER_BROWSER, when a module or a one-shot fetch names the driver \"browser\".
";

const DEFAULT_MAX_BYTES: usize = 8 << 20;
const MAX_RENDER_WAIT_MS: u64 = 60_000;
/// The longest wait after the load event when the request names none.
const DEFAULT_SETTLE_MS: u64 = 3_000;
/// The longest wait after the load event when the request names none and a timer the page set
/// is still to run, or a request that began as one ran has no answer yet. The last timer the
/// driver counts runs within 8 s of the load event: it is set in the first 3 s and its delay is
/// 5 s at most. What it starts has 2 s more.
const DEFAULT_DEFERRED_MS: u64 = 10_000;
/// The time a fetch has before the wait the request names is added. The keeper ends a driver at
/// 90 s plus that wait, so the driver's own answer comes first. A request that names no wait is
/// ended by the keeper at 90 s whatever the page does, so the wait for timers adds nothing
/// here: 30 s to load and 10 s of wait leave the reader its time inside this limit.
const BASE_TIME: Duration = Duration::from_secs(75);
const MAX_REQUEST: u64 = 4 << 20;

static ANSWERED: AtomicBool = AtomicBool::new(false);

/// Takes the right to end the process. A thread that comes second waits for the first to do it.
fn claim() {
    if ANSWERED.swap(true, Ordering::SeqCst) {
        loop {
            std::thread::park();
        }
    }
}

/// Writes the one answer and ends the process. Nothing this process started outlives it.
fn answer(response: &Response) -> ! {
    claim();
    browser::end_all();
    let mut out = std::io::stdout().lock();
    let _ = serde_json::to_writer(&mut out, response);
    let _ = out.write_all(b"\n");
    let _ = out.flush();
    std::process::exit(0)
}

/// Ends the browser and the process when the fetch has run past its time, whatever the thread
/// that reads the page is waiting on.
fn watchdog(deadline: Instant) {
    std::thread::spawn(move || {
        std::thread::sleep(
            deadline.saturating_duration_since(Instant::now()) + Duration::from_secs(5),
        );
        answer(&Response::failed(
            RETRYABLE,
            "timeout",
            "the fetch took longer than the time it has",
        ));
    });
}

/// Has one thread wait for the signals that ask the driver to stop, so that stopping it ends the
/// browser and removes the profile too. Called before any other thread starts: every thread
/// inherits the block, and the signal goes to the one that waits for it.
fn watch_signals() {
    // SAFETY: the set is initialised by sigemptyset before use, and the calls take pointers to
    // values that outlive them.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            libc::sigaddset(&mut set, signal);
        }
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        std::thread::spawn(move || {
            let mut signal: libc::c_int = 0;
            if libc::sigwait(&set, &mut signal) == 0 {
                claim();
                browser::end_all();
                std::process::exit(128 + signal);
            }
        });
    }
}

/// What one run did, written as one line on standard error. It holds what differs from run to
/// run and so has no place in a stored file.
#[derive(Default, Serialize)]
struct Trace {
    schema: &'static str,
    browser: String,
    settled: &'static str,
    #[serde(skip_serializing_if = "str::is_empty")]
    selector: &'static str,
    /// Milliseconds from the load event to the end of the wait.
    waited_ms: u128,
    /// `done` or `unfinished`: what became of the work the page had put off with a timer, when
    /// it had set a timer that the driver counts.
    #[serde(skip_serializing_if = "str::is_empty")]
    deferred: &'static str,
    /// Milliseconds from the load event to the last moment that work was seen going on.
    #[serde(skip_serializing_if = "Option::is_none")]
    deferred_ms: Option<u128>,
    /// `script` or `fallback`: what read the text.
    #[serde(skip_serializing_if = "str::is_empty")]
    reader: &'static str,
    requests: usize,
    skipped: usize,
    refused: Vec<String>,
    connections: usize,
    dials: Vec<TraceDial>,
    elapsed_ms: u128,
}

#[derive(Serialize)]
struct TraceDial {
    host: String,
    port: u16,
    outcome: &'static str,
}

const MAX_TRACE_DIALS: usize = 40;
const MAX_TRACE_REFUSED: usize = 8;

fn write_trace(trace: &mut Trace, proxy: &Proxy, started: Instant) {
    let dials = proxy.dials();
    trace.schema = "tided.browser-trace/v1";
    trace.connections = dials.len();
    trace.dials = dials
        .iter()
        .take(MAX_TRACE_DIALS)
        .map(|d| TraceDial {
            host: d.host.clone(),
            port: d.port,
            outcome: d.outcome.word(),
        })
        .collect();
    trace.refused.truncate(MAX_TRACE_REFUSED);
    trace.elapsed_ms = started.elapsed().as_millis();
    // Written without the macro that panics when the stream is closed: a caller that does not
    // read standard error still gets its answer.
    if let Ok(line) = serde_json::to_string(trace) {
        let mut err = std::io::stderr().lock();
        let _ = err.write_all(line.as_bytes());
        let _ = err.write_all(b"\n");
    }
}

fn invalid(text: impl Into<String>) -> Response {
    Response::failed(CONFIG, "invalid_request", text)
}

/// The class and reason for a navigation the engine gave up on, by the engine's own error
/// identifier. Used only when the driver's proxy has no record that says more.
fn engine_reason(error: &str) -> (&'static str, &'static str) {
    let id = error.strip_prefix("net::").unwrap_or(error);
    if id.starts_with("ERR_CERT_") || id.starts_with("ERR_SSL_") {
        (PERMANENT, "tls_failure")
    } else if id == "ERR_TOO_MANY_REDIRECTS" {
        (PERMANENT, "redirect_refused")
    } else if id == "ERR_TIMED_OUT" || id == "ERR_CONNECTION_TIMED_OUT" {
        (RETRYABLE, "timeout")
    } else if id == "ERR_NAME_NOT_RESOLVED" {
        (RETRYABLE, "dns_failure")
    } else if id.starts_with("ERR_CONNECTION_")
        || id == "ERR_EMPTY_RESPONSE"
        || id == "ERR_SOCKS_CONNECTION_FAILED"
        || id == "ERR_ADDRESS_UNREACHABLE"
    {
        (RETRYABLE, "connection_failed")
    } else {
        (RETRYABLE, "unclassified")
    }
}

fn host_of(raw: &str) -> String {
    url::Url::parse(raw)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_default()
}

/// Turns a page that was not read into the answer that says why.
fn failure(failed: Failure, proxy: &Proxy, requested: &str) -> Response {
    match failed {
        // The keeper classes an HTTP status itself; the driver reports it.
        Failure::Status {
            status,
            url,
            retry_after,
        } => Response {
            status,
            retry_after_s: retry_after,
            error: format!("{url}: the page answered {status}"),
            final_url: url,
            ..Response::default()
        },
        Failure::Astray { url } => Response::failed(
            PERMANENT,
            "redirect_refused",
            format!("{requested}: the page kept sending its frame on, at last to {url}: redirect limit reached"),
        ),
        Failure::NotText { mime, url } => Response {
            final_url: url.clone(),
            ..Response::failed(
                PERMANENT,
                "content_type_mismatch",
                format!("{url}: the address serves {mime}, which this driver does not read"),
            )
        },
        Failure::Navigation {
            error,
            url,
            refused,
        } => {
            let elsewhere = host_of(&url) != host_of(requested);
            if refused {
                return Response::failed(
                    PERMANENT,
                    "redirect_refused",
                    format!("{requested}: sent on to {url}, which is not read"),
                );
            }
            match proxy.last_for(&host_of(&url)) {
                Some(dial) if dial.outcome == Outcome::Blocked && elsewhere => Response::failed(
                    PERMANENT,
                    "redirect_refused",
                    format!(
                        "{requested}: sent on to {url}, which is not read ({})",
                        dial.detail
                    ),
                ),
                Some(dial) if dial.outcome == Outcome::Blocked => {
                    Response::failed(CONFIG, "blocked_host", dial.detail)
                }
                Some(dial) if dial.outcome == Outcome::NoAddress => {
                    Response::failed(RETRYABLE, "dns_failure", dial.detail)
                }
                Some(dial) if dial.outcome == Outcome::Unreachable => {
                    Response::failed(RETRYABLE, "connection_failed", dial.detail)
                }
                _ => {
                    let (class, reason) = engine_reason(&error);
                    Response::failed(
                        class,
                        reason,
                        format!("{url}: the navigation failed ({error})"),
                    )
                }
            }
        }
        Failure::Timeout(text) => {
            Response::failed(RETRYABLE, "timeout", format!("{requested}: {text}"))
        }
        Failure::Selector(text) => invalid(text),
        Failure::Render(text) | Failure::Browser(text) => {
            Response::failed(RETRYABLE, "render_failed", format!("{requested}: {text}"))
        }
    }
}

/// The times of a fetch.
struct Times {
    /// The longest wait after the load event for a page that does not go quiet.
    settle: Duration,
    /// The same for a page that has put work off with a timer.
    deferred: Duration,
    /// How long the fetch may take in all.
    all: Duration,
}

/// The times for the wait a request names, in milliseconds, or 0 for none. A wait that is named
/// is the limit of every page: it is the one the caller asked for.
fn times(render_wait_ms: i64) -> Times {
    let (settle, deferred) = if render_wait_ms > 0 {
        let named = (render_wait_ms as u64).min(MAX_RENDER_WAIT_MS);
        (named, named)
    } else {
        (DEFAULT_SETTLE_MS, DEFAULT_DEFERRED_MS)
    };
    let settle = Duration::from_millis(settle);
    Times {
        settle,
        deferred: Duration::from_millis(deferred),
        all: BASE_TIME + settle,
    }
}

fn run(req: &Request) -> Response {
    let started = Instant::now();
    let shape = req.shape.trim();
    if !matches!(shape, "" | "page" | "raw" | "json") {
        return invalid(format!(
            "shape {shape:?}: this driver reads page, raw and json"
        ));
    }
    let package = match req.capture.trim() {
        "" | "snapshot" => false,
        "package" => true,
        "screenshot" => return invalid("capture \"screenshot\": this driver takes no screenshots; tided-driver-cdp and tided-driver-playwright do"),
        other => return invalid(format!("capture {other:?}: this driver knows snapshot and package")),
    };
    if let Some(tool) = req.tools.iter().map(|t| t.trim()).find(|t| !t.is_empty()) {
        return invalid(format!("tool {tool:?}: this driver has no tools"));
    }
    if let Some(parser) = req.parsers.iter().map(|p| p.trim()).find(|p| !p.is_empty()) {
        return invalid(format!(
            "parser {parser:?}: this driver returns the whole page and applies no parsers"
        ));
    }
    if req.precheck {
        return invalid("this driver answers no precheck: the keeper reads robots.txt itself");
    }
    if !req.headers.is_empty() {
        return invalid("this driver sends no request headers of the caller's: a page's requests go to hosts the caller did not name");
    }
    if !req.redirect_hosts.is_empty() {
        return invalid("this driver does not hold a fetch to a host list yet");
    }
    if !req.reader.trim().is_empty() {
        return invalid(format!(
            "reader {:?}: this driver applies no reader",
            req.reader.trim()
        ));
    }
    if req.render_wait_ms < 0 {
        return invalid("render_wait_ms must be non-negative");
    }
    let max_bytes = if req.max_bytes > 0 {
        req.max_bytes as usize
    } else {
        DEFAULT_MAX_BYTES
    };
    let times = times(req.render_wait_ms);
    let wait_selector = match req.wait_selector.trim() {
        "" => std::env::var("TIDED_WAIT_SELECTOR")
            .unwrap_or_default()
            .trim()
            .to_string(),
        named => named.to_string(),
    };

    let policy = Policy::from_env();
    let requested = req.source.trim();
    let parsed = match guard::check_url(requested, policy) {
        Ok(parsed) => parsed,
        Err(Denied::Malformed(text)) => return invalid(text),
        Err(Denied::Blocked(text)) => return Response::failed(CONFIG, "blocked_host", text),
        Err(Denied::NoAddress(text)) => return Response::failed(RETRYABLE, "dns_failure", text),
    };
    let browser_path = match browser::find(&req.browser_path) {
        Ok(path) => path,
        Err(text) => return Response::failed(CONFIG, "no_browser", text),
    };
    let proxy = match Proxy::start(policy) {
        Ok(proxy) => proxy,
        Err(e) => {
            return Response::failed(
                RETRYABLE,
                "render_failed",
                format!("the driver's proxy did not start: {e}"),
            )
        }
    };
    proxy.approve(parsed.host_str().unwrap_or_default());
    let deadline = started + times.all;
    watchdog(deadline);
    let (browser, transport) =
        match browser::launch(&browser_path, proxy.port, &std::env::temp_dir()) {
            Ok(started) => started,
            Err(text) => {
                return Response::failed(
                    RETRYABLE,
                    "render_failed",
                    format!("the browser did not start: {text}"),
                )
            }
        };

    let opts = session::Options {
        url: parsed.as_str().to_string(),
        settle: times.settle,
        deferred: times.deferred,
        max_chars: max_bytes,
        want_html: package || req.keep_raw || matches!(shape, "raw" | "json"),
        want_outline: package,
        want_data: package,
        wait_selector,
        policy,
        approve: Box::new(proxy.approver()),
    };
    let mut cdp = cdp::Cdp::new(Box::new(transport));
    let mut page = session::Page::default();
    let read = session::read(&mut cdp, &opts, deadline, &mut page);
    // Ended, and not asked to close: it would then let go of the requests it still holds.
    drop(browser);

    // The trace says what the run saw whether or not the page was read.
    let mut trace = Trace {
        browser: page.product.clone(),
        settled: page.settled,
        selector: page.selector,
        waited_ms: page.waited.as_millis(),
        deferred: page.deferred,
        deferred_ms: (!page.deferred.is_empty()).then_some(page.deferred_for.as_millis()),
        reader: page.reader,
        requests: page.requests,
        skipped: page.skipped,
        refused: page.refused.clone(),
        ..Trace::default()
    };
    let response = match read {
        Err(failed) => failure(failed, &proxy, requested),
        Ok(()) => {
            // The proxy is the guard. A page that arrived without a connection through it came
            // some other way, and is not handed on.
            if !proxy.connected_to(parsed.host_str().unwrap_or_default()) {
                Response::failed(RETRYABLE, "render_failed", format!("{requested}: the browser reached the page without the driver's proxy; nothing is returned"))
            } else if package {
                let driver = if req.driver.trim().is_empty() {
                    "browser"
                } else {
                    req.driver.trim()
                };
                match shape::package(
                    &page,
                    driver,
                    &req.tools,
                    req.render_wait_ms.max(0) as u64,
                    max_bytes,
                ) {
                    Ok(files) => Response {
                        files,
                        final_url: page.final_url,
                        content_type: "application/json".into(),
                        title: page.title,
                        raw_bytes: page.html_bytes,
                        status: page.status,
                        ..Response::default()
                    },
                    Err(Unfit::TooLarge(text)) => Response::failed(CONFIG, "too_large", text),
                    Err(Unfit::NoHtml(text)) => Response::failed(RETRYABLE, "render_failed", text),
                }
            } else {
                match shape::snapshot(&page, shape, req.keep_raw, max_bytes) {
                    Ok(snapshot) => Response {
                        files: snapshot.files,
                        final_url: page.final_url,
                        content_type: snapshot.content_type,
                        title: page.title,
                        raw_bytes: page.html_bytes,
                        reader_truncated: snapshot.truncated,
                        status: page.status,
                        ..Response::default()
                    },
                    Err(Unfit::TooLarge(text)) => Response::failed(CONFIG, "too_large", text),
                    Err(Unfit::NoHtml(text)) => Response::failed(RETRYABLE, "render_failed", text),
                }
            }
        }
    };
    write_trace(&mut trace, &proxy, started);
    response
}

fn main() {
    match std::env::args().nth(1).as_deref() {
        None | Some("fetch-worker") => {}
        // The driver's own second process: see browser.rs.
        Some("--supervise") => {
            let args: Vec<String> = std::env::args().skip(2).collect();
            std::process::exit(browser::supervise(&args));
        }
        // These write without the macros that panic when the stream is closed.
        Some("--version") | Some("-V") => {
            let line = format!("tided-driver-browser {}\n", env!("CARGO_PKG_VERSION"));
            let _ = std::io::stdout().write_all(line.as_bytes());
            return;
        }
        Some("--help") | Some("-h") => {
            let _ = std::io::stdout().write_all(USAGE.as_bytes());
            return;
        }
        Some(other) => {
            let text = format!("tided-driver-browser: unknown argument {other}\n\n{USAGE}");
            let _ = std::io::stderr().write_all(text.as_bytes());
            std::process::exit(2);
        }
    }
    watch_signals();
    let mut raw = String::new();
    let response = match std::io::stdin()
        .lock()
        .take(MAX_REQUEST + 1)
        .read_to_string(&mut raw)
    {
        Err(e) => invalid(format!("read request: {e}")),
        Ok(_) if raw.len() as u64 > MAX_REQUEST => invalid("the request is larger than 4 MiB"),
        Ok(_) => match serde_json::from_str::<Request>(&raw) {
            Err(e) => invalid(format!("decode request: {e}")),
            Ok(request) => run(&request),
        },
    };
    answer(&response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_engines_error_names_map_to_the_keepers_reasons() {
        assert_eq!(
            engine_reason("net::ERR_CERT_AUTHORITY_INVALID"),
            (PERMANENT, "tls_failure")
        );
        assert_eq!(
            engine_reason("net::ERR_SSL_PROTOCOL_ERROR"),
            (PERMANENT, "tls_failure")
        );
        assert_eq!(
            engine_reason("net::ERR_TOO_MANY_REDIRECTS"),
            (PERMANENT, "redirect_refused")
        );
        assert_eq!(
            engine_reason("net::ERR_CONNECTION_TIMED_OUT"),
            (RETRYABLE, "timeout")
        );
        assert_eq!(
            engine_reason("net::ERR_CONNECTION_RESET"),
            (RETRYABLE, "connection_failed")
        );
        assert_eq!(
            engine_reason("net::ERR_ABORTED"),
            (RETRYABLE, "unclassified")
        );
        assert_eq!(engine_reason(""), (RETRYABLE, "unclassified"));
    }

    fn refused_before_any_browser(raw: &str) -> Response {
        run(&serde_json::from_str::<Request>(raw).unwrap())
    }

    #[test]
    fn a_request_this_driver_cannot_serve_is_refused_before_anything_starts() {
        for (raw, reason) in [
            (
                r#"{"source":"https://example.org/","shape":"feed"}"#,
                "invalid_request",
            ),
            (
                r#"{"source":"https://example.org/","capture":"screenshot"}"#,
                "invalid_request",
            ),
            (
                r#"{"source":"https://example.org/","capture":"film"}"#,
                "invalid_request",
            ),
            (
                r#"{"source":"https://example.org/","tools":["screenshot"]}"#,
                "invalid_request",
            ),
            (
                r#"{"source":"https://example.org/","parsers":["tables"]}"#,
                "invalid_request",
            ),
            (
                r#"{"source":"https://example.org/","precheck":true}"#,
                "invalid_request",
            ),
            (
                r#"{"source":"https://example.org/","headers":{"Authorization":"Bearer x"}}"#,
                "invalid_request",
            ),
            (
                r#"{"source":"https://example.org/","redirect_hosts":["example.org"]}"#,
                "invalid_request",
            ),
            (
                r#"{"source":"https://example.org/","reader":"pdf"}"#,
                "invalid_request",
            ),
            (
                r#"{"source":"https://example.org/","render_wait_ms":-1}"#,
                "invalid_request",
            ),
            (r#"{"source":"ftp://example.org/"}"#, "invalid_request"),
            (
                r#"{"source":"https://user:pw@example.org/"}"#,
                "invalid_request",
            ),
            (r#"{"source":""}"#, "invalid_request"),
            (r#"{"source":"http://10.0.0.1/"}"#, "blocked_host"),
            (
                r#"{"source":"http://169.254.169.254/latest/meta-data/"}"#,
                "blocked_host",
            ),
            (r#"{"source":"http://printer.local/"}"#, "blocked_host"),
        ] {
            let response = refused_before_any_browser(raw);
            assert_eq!(
                (response.outcome.as_str(), response.reason.as_str()),
                (CONFIG, reason),
                "{raw}: {}",
                response.error
            );
            assert!(response.files.is_empty() && !response.error.is_empty());
        }
        // The value of a header the caller sent is not repeated in the refusal.
        assert!(!refused_before_any_browser(
            r#"{"source":"https://example.org/","headers":{"Authorization":"Bearer sk-live"}}"#
        )
        .error
        .contains("sk-live"));
    }

    #[test]
    fn a_page_that_was_not_read_is_answered_by_kind() {
        let proxy = Proxy::start(Policy::default()).unwrap();
        let status = failure(
            Failure::Status {
                status: 429,
                url: "https://example.org/a".into(),
                retry_after: 30,
            },
            &proxy,
            "https://example.org/a",
        );
        assert_eq!(
            (
                status.status,
                status.retry_after_s,
                status.outcome.as_str(),
                status.final_url.as_str()
            ),
            (429, 30, "", "https://example.org/a")
        );
        let pdf = failure(
            Failure::NotText {
                mime: "application/pdf".into(),
                url: "https://example.org/p".into(),
            },
            &proxy,
            "https://example.org/p",
        );
        assert_eq!(
            (pdf.outcome.as_str(), pdf.reason.as_str()),
            (PERMANENT, "content_type_mismatch")
        );
        let sent_on = failure(
            Failure::Navigation {
                error: "net::ERR_ADDRESS_UNREACHABLE".into(),
                url: "http://192.168.0.1/".into(),
                refused: true,
            },
            &proxy,
            "https://example.org/a",
        );
        assert_eq!(
            (sent_on.outcome.as_str(), sent_on.reason.as_str()),
            (PERMANENT, "redirect_refused")
        );
        let astray = failure(
            Failure::Astray {
                url: "https://example.org/6".into(),
            },
            &proxy,
            "https://example.org/a",
        );
        assert_eq!(
            (
                astray.outcome.as_str(),
                astray.reason.as_str(),
                astray.error.as_str()
            ),
            (
                PERMANENT,
                "redirect_refused",
                "https://example.org/a: the page kept sending its frame on, at last to https://example.org/6: redirect limit reached"
            )
        );
        let tls = failure(
            Failure::Navigation {
                error: "net::ERR_CERT_DATE_INVALID".into(),
                url: "https://example.org/a".into(),
                refused: false,
            },
            &proxy,
            "https://example.org/a",
        );
        assert_eq!(
            (tls.outcome.as_str(), tls.reason.as_str()),
            (PERMANENT, "tls_failure")
        );
        let slow = failure(
            Failure::Timeout("the page did not load in 30 s".into()),
            &proxy,
            "https://example.org/a",
        );
        assert_eq!(
            (slow.outcome.as_str(), slow.reason.as_str()),
            (RETRYABLE, "timeout")
        );
        let crash = failure(
            Failure::Render("the page crashed".into()),
            &proxy,
            "https://example.org/a",
        );
        assert_eq!(
            (crash.outcome.as_str(), crash.reason.as_str()),
            (RETRYABLE, "render_failed")
        );
        // A selector that was not there when the wait ended may be there on another try. One
        // the browser does not take never will be.
        let missing = failure(
            Failure::Timeout(
                "nothing matched the selector \"#late\" in the 3.0 s waited after the page loaded"
                    .into(),
            ),
            &proxy,
            "https://example.org/a",
        );
        assert_eq!(
            (missing.outcome.as_str(), missing.reason.as_str()),
            (RETRYABLE, "timeout")
        );
        assert!(
            missing.error.starts_with("https://example.org/a: ")
                && missing.error.contains("\"#late\"")
        );
        let unusable = failure(
            Failure::Selector(
                "wait_selector \"p[\": the browser does not take it as a selector".into(),
            ),
            &proxy,
            "https://example.org/a",
        );
        assert_eq!(
            (unusable.outcome.as_str(), unusable.reason.as_str()),
            (CONFIG, "invalid_request")
        );
    }

    #[test]
    fn a_wait_the_request_names_is_the_one_limit_of_the_wait() {
        let limits = |named| {
            let times = times(named);
            (times.settle.as_millis(), times.deferred.as_millis())
        };
        // With none named: 3 s for a page that does not go quiet, 10 s for one that has put
        // work off with a timer.
        assert_eq!(limits(0), (3_000, 10_000));
        assert_eq!(limits(8_000), (8_000, 8_000));
        assert_eq!(limits(600), (600, 600));
        assert_eq!(limits(600_000), (60_000, 60_000));
    }

    #[test]
    fn a_fetch_ends_before_the_keeper_would_end_it() {
        // The keeper ends a driver after 90 s and the wait the request names. A fetch is over
        // before that whatever was named, and has the wait on top of the time it takes without.
        assert_eq!(times(0).all, Duration::from_secs(78));
        assert_eq!(times(60_000).all, Duration::from_secs(135));
    }

    #[test]
    fn the_trace_says_how_the_wait_ended_and_what_it_waited_for() {
        let line = |trace: &Trace| -> serde_json::Value {
            serde_json::from_str(&serde_json::to_string(trace).unwrap()).unwrap()
        };
        let quiet = line(&Trace {
            settled: "quiet",
            waited_ms: 512,
            ..Trace::default()
        });
        assert_eq!(
            (quiet["settled"].as_str(), quiet["waited_ms"].as_u64()),
            (Some("quiet"), Some(512))
        );
        // A page with no timer that counts says nothing of one.
        assert!(
            quiet.get("deferred").is_none()
                && quiet.get("deferred_ms").is_none()
                && quiet.get("selector").is_none()
        );
        let waited = line(&Trace {
            settled: "quiet",
            waited_ms: 4790,
            deferred: "done",
            deferred_ms: Some(4255),
            ..Trace::default()
        });
        assert_eq!(
            (waited["deferred"].as_str(), waited["deferred_ms"].as_u64()),
            (Some("done"), Some(4255))
        );
    }
}
