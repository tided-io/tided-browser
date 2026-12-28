//! One navigation: open a page in a context of its own, answer every request it makes, wait
//! until it has loaded and gone quiet, and collect what a reader needs from it.

use crate::cdp::{Cdp, Incoming};
use crate::guard::{self, Policy};
use base64::Engine;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// A page counts as quiet when nothing is in flight and no network event came for this long.
const QUIET: Duration = Duration::from_millis(500);
/// How long a document may take to fire its load event.
const LOAD_TIMEOUT: Duration = Duration::from_secs(30);
/// How long one protocol command may take to be answered.
const CALL_TIMEOUT: Duration = Duration::from_secs(20);
/// How often a selector that is waited for is looked for.
const PROBE_EVERY: Duration = Duration::from_millis(100);
/// How many JSON responses of a page are kept, and how large each may be.
pub const MAX_DATA: usize = 16;
pub const MAX_DATA_BYTES: usize = 256 << 10;
/// How many refused requests are named in the trace.
const MAX_REFUSED: usize = 32;

/// What to read and how long to wait for it.
pub struct Options {
    pub url: String,
    /// The longest wait after the load event for the page to go quiet.
    pub settle: Duration,
    /// The most UTF-16 units of text, and of HTML when it is wanted, to bring back.
    pub max_chars: usize,
    pub want_html: bool,
    pub want_outline: bool,
    pub want_data: bool,
    /// A CSS selector to wait for after the load event, or empty.
    pub wait_selector: String,
    pub policy: Policy,
    /// Called with the host of each request the driver lets through, before the request goes on:
    /// the driver's proxy connects to approved hosts only.
    pub approve: Box<dyn Fn(&str)>,
}

/// One JSON response the page loaded.
#[derive(Debug, Clone)]
pub struct Captured {
    pub url: String,
    pub status: u16,
    pub body: Vec<u8>,
    pub truncated: bool,
}

/// What was collected from a page that loaded, and what the run saw of one that was not read.
#[derive(Debug, Default)]
pub struct Page {
    pub final_url: String,
    pub status: u16,
    pub mime: String,
    pub title: String,
    pub product: String,
    /// How the wait ended: `quiet`, `settle_time` or `load_timeout`.
    pub settled: &'static str,
    /// What became of the selector that was waited for: empty, `found` or `missing`.
    pub selector: &'static str,
    /// What read the text: `script`, the driver's own reader, or `fallback`, the engine's layout
    /// text, which the driver falls back to when its reader fails on a page.
    pub reader: &'static str,
    pub text: String,
    pub text_truncated: bool,
    pub links: Vec<(String, String)>,
    pub html: Option<String>,
    pub html_truncated: bool,
    pub html_bytes: usize,
    /// The accessibility tree as the engine reports it, when it was asked for.
    pub ax_nodes: Option<Value>,
    pub data: Vec<Captured>,
    pub requests: usize,
    pub skipped: usize,
    pub refused: Vec<String>,
}

/// Why nothing was collected.
#[derive(Debug)]
pub enum Failure {
    /// The page's own answer: an HTTP status of 400 or above for the document.
    Status {
        status: u16,
        url: String,
        retry_after: u32,
    },
    /// No document arrived. `url` is the address the last document request went to, and
    /// `refused` says the driver itself refused that request.
    Navigation {
        error: String,
        url: String,
        refused: bool,
    },
    /// The address serves something this driver does not read.
    NotText {
        mime: String,
        url: String,
    },
    Timeout(String),
    /// The page was reached and could not be read.
    Render(String),
    /// The browser stopped answering.
    Browser(String),
}

impl From<String> for Failure {
    fn from(text: String) -> Failure {
        Failure::Browser(text)
    }
}

#[derive(Clone)]
struct Seen {
    url: String,
    status: u16,
    mime: String,
    retry_after: u32,
}

struct Net {
    /// The page's top frame.
    frame: String,
    in_flight: HashSet<String>,
    finished: HashSet<String>,
    responses: HashMap<String, Seen>,
    json: Vec<String>,
    /// The document the top frame shows, by the id of the request that loaded it.
    committed: Option<String>,
    /// The address the engine could not load, when the frame shows its error page for it.
    unreachable: Option<String>,
    /// The requests for a document of the top frame, and the engine's word on the last that failed.
    document_requests: HashSet<String>,
    document_error: Option<String>,
    /// The latest document response of the top frame.
    last_document: Option<String>,
    /// Where the latest document request of the top frame went, and whether it was refused here.
    document_url: String,
    document_refused: bool,
    nav_started: Instant,
    last: Option<Instant>,
    loaded: Option<Instant>,
    dom_ready: bool,
    gone: Option<String>,
    requests: usize,
    skipped: usize,
    refused: Vec<String>,
}

struct Run<'a> {
    cdp: &'a mut Cdp,
    session: String,
    policy: Policy,
    approve: &'a dyn Fn(&str),
    net: Net,
    deadline: Instant,
}

/// What the driver does with one request of the page.
enum Verdict {
    /// Let it through. The host is named when the request leaves the browser.
    Go(Option<String>),
    Skip,
    Refuse(String),
}

fn judge(url: &str, kind: &str, policy: Policy) -> Verdict {
    if matches!(kind, "Image" | "Media" | "Font") {
        return Verdict::Skip;
    }
    let scheme = url.split(':').next().unwrap_or("").to_ascii_lowercase();
    match scheme.as_str() {
        "http" | "https" => match guard::check_form(url, policy) {
            Ok(parsed) => Verdict::Go(parsed.host_str().map(str::to_string)),
            Err(denied) => Verdict::Refuse(denied.text().to_string()),
        },
        // These never leave the browser.
        "data" | "blob" | "about" => Verdict::Go(None),
        other => Verdict::Refuse(format!("a request with scheme {other} is not made")),
    }
}

/// The media type without its parameters, in lower case.
fn media_type(mime: &str) -> String {
    mime.split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

fn is_json(mime: &str) -> bool {
    let m = media_type(mime);
    m == "application/json" || m == "text/json" || m.ends_with("+json")
}

/// A document the browser lays out itself, as against one it shows the source of.
pub(crate) fn is_html(mime: &str) -> bool {
    let m = media_type(mime);
    m.is_empty() || m == "text/html" || m == "application/xhtml+xml"
}

fn header<'a>(headers: &'a Value, name: &str) -> Option<&'a str> {
    headers
        .as_object()?
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .and_then(|(_, v)| v.as_str())
}

impl Run<'_> {
    fn on_event(&mut self, method: &str, params: &Value) -> Result<(), String> {
        let text = |v: &Value| v.as_str().unwrap_or("").to_string();
        let now = Instant::now();
        match method {
            "Fetch.requestPaused" => {
                let id = text(&params["requestId"]);
                let url = text(&params["request"]["url"]);
                let kind = params["resourceType"].as_str().unwrap_or("");
                let document = kind == "Document"
                    && params["frameId"].as_str() == Some(self.net.frame.as_str());
                self.net.requests += 1;
                let verdict = judge(&url, kind, self.policy);
                if document {
                    self.net.document_refused = matches!(verdict, Verdict::Refuse(_));
                    self.net.document_url = url;
                }
                let session = self.session.clone();
                match verdict {
                    Verdict::Go(host) => {
                        // Approved before the request goes on, so the proxy knows the host by
                        // the time the browser connects.
                        if let Some(host) = host {
                            (self.approve)(&host);
                        }
                        self.cdp.send(
                            "Fetch.continueRequest",
                            json!({ "requestId": id }),
                            &session,
                        )?;
                    }
                    Verdict::Skip => {
                        self.net.skipped += 1;
                        self.cdp.send(
                            "Fetch.failRequest",
                            json!({ "requestId": id, "errorReason": "BlockedByClient" }),
                            &session,
                        )?;
                    }
                    Verdict::Refuse(why) => {
                        if self.net.refused.len() < MAX_REFUSED {
                            self.net.refused.push(why);
                        }
                        self.cdp.send(
                            "Fetch.failRequest",
                            json!({ "requestId": id, "errorReason": "AddressUnreachable" }),
                            &session,
                        )?;
                    }
                }
            }
            "Network.requestWillBeSent" => {
                let id = text(&params["requestId"]);
                // A document of the top frame. An engine that names no frame here is taken to
                // mean the top one.
                if params["type"].as_str() == Some("Document")
                    && params["frameId"]
                        .as_str()
                        .is_none_or(|f| f == self.net.frame.as_str())
                {
                    self.net.document_requests.insert(id.clone());
                }
                self.net.in_flight.insert(id);
                self.net.last = Some(now);
            }
            "Network.responseReceived" => {
                let id = text(&params["requestId"]);
                let response = &params["response"];
                let status = response["status"].as_u64().unwrap_or(0).min(999) as u16;
                let mime = text(&response["mimeType"]);
                let kind = params["type"].as_str().unwrap_or("");
                if matches!(kind, "XHR" | "Fetch")
                    && (200..300).contains(&status)
                    && is_json(&mime)
                    && self.net.json.len() < MAX_DATA
                {
                    self.net.json.push(id.clone());
                }
                if kind == "Document" && params["frameId"].as_str() == Some(self.net.frame.as_str())
                {
                    self.net.last_document = Some(id.clone());
                }
                let retry_after = header(&response["headers"], "retry-after")
                    .and_then(|v| v.trim().parse::<u32>().ok())
                    .unwrap_or(0);
                self.net.responses.insert(
                    id,
                    Seen {
                        url: text(&response["url"]),
                        status,
                        mime,
                        retry_after,
                    },
                );
                self.net.last = Some(now);
            }
            "Network.loadingFinished" => {
                let id = text(&params["requestId"]);
                self.net.in_flight.remove(&id);
                self.net.finished.insert(id);
                self.net.last = Some(now);
            }
            "Network.loadingFailed" => {
                let id = params["requestId"].as_str().unwrap_or("");
                if self.net.document_requests.contains(id) {
                    self.net.document_error = params["errorText"]
                        .as_str()
                        .filter(|e| !e.is_empty())
                        .map(str::to_string);
                }
                self.net.in_flight.remove(id);
                self.net.last = Some(now);
            }
            "Page.frameNavigated" => {
                let frame = &params["frame"];
                if frame["id"].as_str() == Some(self.net.frame.as_str())
                    && frame.get("parentId").is_none()
                {
                    let loader = text(&frame["loaderId"]);
                    if self.net.committed.as_deref() != Some(loader.as_str()) {
                        // Another document took the frame: the wait starts again for it.
                        if self.net.committed.is_some() {
                            self.net.loaded = None;
                            self.net.dom_ready = false;
                            self.net.nav_started = now;
                        }
                        self.net.committed = Some(loader);
                    }
                    // Set when the frame shows the engine's own page for an address it could
                    // not load.
                    self.net.unreachable = frame["unreachableUrl"]
                        .as_str()
                        .filter(|u| !u.is_empty())
                        .map(str::to_string);
                }
            }
            "Page.loadEventFired" => self.net.loaded = Some(now),
            "Page.domContentEventFired" => self.net.dom_ready = true,
            "Page.javascriptDialogOpening" => {
                // A dialog stops the page until it is answered; the answer is always "no".
                let session = self.session.clone();
                self.cdp.send(
                    "Page.handleJavaScriptDialog",
                    json!({ "accept": false }),
                    &session,
                )?;
            }
            "Inspector.targetCrashed" => self.net.gone = Some("the page crashed".into()),
            "Inspector.detached" | "Target.detachedFromTarget" => {
                self.net.gone = Some("the page went away".into())
            }
            _ => {}
        }
        Ok(())
    }

    fn take(&mut self, message: Incoming) -> Result<(), String> {
        if let Incoming::Event {
            method,
            params,
            session,
        } = message
        {
            if session == self.session {
                self.on_event(&method, &params)?;
            }
        }
        Ok(())
    }

    /// Sends a command to `session` and reads until its answer, handling events on the way.
    fn call_on(&mut self, session: &str, method: &str, params: Value) -> Result<Value, String> {
        let id = self.cdp.send(method, params, session)?;
        let until = self.deadline.min(Instant::now() + CALL_TIMEOUT);
        loop {
            match self.cdp.next(until)? {
                None => return Err(format!("{method}: the browser did not answer")),
                Some(Incoming::Reply { id: got, result }) if got == id => {
                    return result.map_err(|e| format!("{method}: {e}"))
                }
                Some(other) => self.take(other)?,
            }
        }
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let session = self.session.clone();
        self.call_on(&session, method, params)
    }

    /// Starts the navigation. The engine answers when the address has, so the wait is the one a
    /// page has to load, and running out of it is a timeout of the site's, not a fault here.
    fn navigate(&mut self, url: &str) -> Result<Value, Failure> {
        let session = self.session.clone();
        let id = self
            .cdp
            .send("Page.navigate", json!({ "url": url }), &session)?;
        let until = self.deadline.min(Instant::now() + LOAD_TIMEOUT);
        loop {
            match self.cdp.next(until)? {
                None => {
                    return Err(Failure::Timeout(format!(
                        "{url}: no answer in {} s",
                        LOAD_TIMEOUT.as_secs()
                    )))
                }
                Some(Incoming::Reply { id: got, result }) if got == id => {
                    return result.map_err(|e| Failure::Browser(format!("Page.navigate: {e}")))
                }
                Some(other) => self.take(other)?,
            }
        }
    }

    /// Handles what arrives for a while.
    fn pump(&mut self, wait: Duration) -> Result<(), String> {
        let until = self.deadline.min(Instant::now() + wait);
        while let Some(message) = self.cdp.next(until)? {
            self.take(message)?;
        }
        Ok(())
    }

    fn selector_is_there(&mut self, selector: &str) -> bool {
        let expression = format!(
            "!!document.querySelector({})",
            Value::String(selector.to_string())
        );
        self.call(
            "Runtime.evaluate",
            json!({ "expression": expression, "returnByValue": true }),
        )
        .map(|answer| answer["result"]["value"].as_bool() == Some(true))
        .unwrap_or(false)
    }

    /// Waits for the page to load, for the selector when one is waited for, and for quiet.
    fn settle(
        &mut self,
        settle: Duration,
        selector: &str,
    ) -> Result<(&'static str, &'static str), Failure> {
        let mut found = selector.is_empty();
        let mut next_probe = Instant::now();
        let named = |found: bool| {
            if selector.is_empty() {
                ""
            } else if found {
                "found"
            } else {
                "missing"
            }
        };
        loop {
            let now = Instant::now();
            if let Some(why) = self.net.gone.take() {
                return Err(Failure::Render(why));
            }
            match self.net.loaded {
                Some(at) => {
                    let waited = now.duration_since(at);
                    if waited >= settle {
                        return Ok(("settle_time", named(found)));
                    }
                    if !found {
                        if now >= next_probe {
                            found = self.selector_is_there(selector);
                            next_probe = Instant::now() + PROBE_EVERY;
                            continue;
                        }
                    } else {
                        let quiet = self.net.in_flight.is_empty()
                            && self.net.last.is_none_or(|t| now.duration_since(t) >= QUIET);
                        if quiet && waited >= QUIET.min(settle) {
                            return Ok(("quiet", named(found)));
                        }
                    }
                }
                None if now.duration_since(self.net.nav_started) >= LOAD_TIMEOUT => {
                    if self.net.dom_ready {
                        return Ok(("load_timeout", named(found)));
                    }
                    return Err(Failure::Timeout(format!(
                        "the page did not load in {} s",
                        LOAD_TIMEOUT.as_secs()
                    )));
                }
                None => {}
            }
            if now >= self.deadline {
                return Err(Failure::Timeout(
                    "the page took longer than the time this fetch has".into(),
                ));
            }
            let step = self.deadline.min(now + Duration::from_millis(50));
            if let Some(message) = self.cdp.next(step)? {
                self.take(message)?;
            }
        }
    }
}

/// The script that reads the page. It runs in a world of its own, where the page's scripts
/// cannot have replaced the functions it uses, and returns one JSON string.
const EXTRACT: &str = include_str!("extract.js");

/// What is asked for when the script above fails: the layout text the engine computes itself,
/// within the same limit. It applies none of the script's own rules, and the trace says it ran.
const FALLBACK: &str = "(() => { const t = document.body ? document.body.innerText : ''; const c = t.length > __MAX__ ? t.slice(0, __MAX__ - 1) : t; return JSON.stringify({title: '', text: c.toWellFormed ? c.toWellFormed() : c, truncated: t.length > __MAX__, links: [], html_bytes: 0}); })()";

/// Reads one page into `page`. `cdp` is connected to a browser that has no page of ours yet.
/// When the page is not read, `page` still holds what the run saw of it: the browser, how the
/// wait went, and the requests that were made, skipped and refused.
pub fn read(
    cdp: &mut Cdp,
    opts: &Options,
    deadline: Instant,
    page: &mut Page,
) -> Result<(), Failure> {
    let net = Net {
        frame: String::new(),
        in_flight: HashSet::new(),
        finished: HashSet::new(),
        responses: HashMap::new(),
        json: Vec::new(),
        committed: None,
        unreachable: None,
        document_requests: HashSet::new(),
        document_error: None,
        last_document: None,
        document_url: opts.url.clone(),
        document_refused: false,
        nav_started: Instant::now(),
        last: None,
        loaded: None,
        dom_ready: false,
        gone: None,
        requests: 0,
        skipped: 0,
        refused: Vec::new(),
    };
    let mut run = Run {
        cdp,
        session: String::new(),
        policy: opts.policy,
        approve: opts.approve.as_ref(),
        net,
        deadline,
    };
    let read = collect(&mut run, opts, page);
    page.requests = run.net.requests;
    page.skipped = run.net.skipped;
    page.refused = std::mem::take(&mut run.net.refused);
    read
}

/// Opens the page, waits for it and collects what a reader needs from it.
fn collect(run: &mut Run, opts: &Options, page: &mut Page) -> Result<(), Failure> {
    if let Ok(version) = run.call_on("", "Browser.getVersion", json!({})) {
        page.product = version["product"].as_str().unwrap_or("").to_string();
    }
    // A context of its own: no cookie, cache entry or stored value is shared with another fetch.
    let context = run
        .call_on(
            "",
            "Target.createBrowserContext",
            json!({ "disposeOnDetach": true }),
        )
        .ok();
    let context_id = context
        .as_ref()
        .and_then(|c| c["browserContextId"].as_str())
        .map(str::to_string);
    let mut target = json!({ "url": "about:blank" });
    if let Some(id) = &context_id {
        target["browserContextId"] = json!(id);
        let _ = run.call_on(
            "",
            "Browser.setDownloadBehavior",
            json!({ "behavior": "deny", "browserContextId": id }),
        );
    }
    let target_id = run.call_on("", "Target.createTarget", target)?["targetId"]
        .as_str()
        .unwrap_or("")
        .to_string();
    let attached = run.call_on(
        "",
        "Target.attachToTarget",
        json!({ "targetId": target_id, "flatten": true }),
    )?;
    run.session = attached["sessionId"]
        .as_str()
        .ok_or_else(|| "Target.attachToTarget: no session".to_string())?
        .to_string();

    run.call("Page.enable", json!({}))?;
    let tree = run.call("Page.getFrameTree", json!({}))?;
    run.net.frame = tree["frameTree"]["frame"]["id"]
        .as_str()
        .unwrap_or("")
        .to_string();
    run.call("Network.enable", json!({}))?;
    run.call(
        "Fetch.enable",
        json!({ "patterns": [{ "urlPattern": "*", "requestStage": "Request" }] }),
    )?;

    run.net.nav_started = Instant::now();
    let nav = run.navigate(&opts.url)?;
    if run.net.frame.is_empty() {
        run.net.frame = nav["frameId"].as_str().unwrap_or("").to_string();
    }
    if let Some(error) = nav["errorText"].as_str().filter(|e| !e.is_empty()) {
        // The document's own answer may still be on its way behind the failure.
        run.pump(Duration::from_millis(200))?;
        let seen = run
            .net
            .last_document
            .as_ref()
            .and_then(|id| run.net.responses.get(id))
            .cloned();
        return Err(match seen {
            Some(s) if s.status >= 400 => Failure::Status {
                status: s.status,
                url: s.url,
                retry_after: s.retry_after,
            },
            Some(s) if (200..300).contains(&s.status) && !is_html(&s.mime) => Failure::NotText {
                mime: media_type(&s.mime),
                url: s.url,
            },
            _ => Failure::Navigation {
                error: error.to_string(),
                url: run.net.document_url.clone(),
                refused: run.net.document_refused,
            },
        });
    }
    if run.net.committed.is_none() {
        run.net.committed = nav["loaderId"].as_str().map(str::to_string);
    }
    let (settled, selector) = run.settle(opts.settle, &opts.wait_selector)?;
    page.settled = settled;
    page.selector = selector;

    // The answer of the document the frame shows decides before anything is read from it. A
    // document with no answer from a server is the engine's own page for an address it could not
    // load, or one the page made up: neither is the page that was asked for.
    let loader = run.net.committed.clone().unwrap_or_default();
    let Some(seen) = run.net.responses.get(&loader).cloned() else {
        let load_failed = run.net.unreachable.is_some() || run.net.document_error.is_some();
        return Err(Failure::Navigation {
            error: run
                .net
                .document_error
                .clone()
                .unwrap_or_else(|| "the frame shows a document no server answered".into()),
            url: run
                .net
                .unreachable
                .clone()
                .unwrap_or_else(|| run.net.document_url.clone()),
            // With no failed load behind it, the document is one the page made up: an address
            // that is not read, like one the guard refused.
            refused: run.net.document_refused || !load_failed,
        });
    };
    page.status = seen.status;
    page.mime = media_type(&seen.mime);
    // Where the page is comes from the engine, never from a script in the page.
    page.final_url = seen.url.clone();
    if seen.status >= 400 {
        return Err(Failure::Status {
            status: seen.status,
            url: seen.url,
            retry_after: seen.retry_after,
        });
    }
    if !matches!(
        seen.url
            .split(':')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str(),
        "http" | "https"
    ) {
        return Err(Failure::Navigation {
            error: "the frame shows a document that is not a web address".into(),
            url: seen.url,
            refused: true,
        });
    }

    let script = EXTRACT
        .replace("__MAX__", &opts.max_chars.to_string())
        .replace("__HTML__", if opts.want_html { "true" } else { "false" });
    let frame = run.net.frame.clone();
    let world = run
        .call(
            "Page.createIsolatedWorld",
            json!({ "frameId": frame, "worldName": "tided" }),
        )
        .ok()
        .and_then(|w| w["executionContextId"].as_i64());
    let fallback = FALLBACK.replace("__MAX__", &opts.max_chars.to_string());
    let mut read_out: Option<Value> = None;
    for (reader, expression) in [("script", script.as_str()), ("fallback", fallback.as_str())] {
        let mut params =
            json!({ "expression": expression, "returnByValue": true, "timeout": 15000 });
        if let Some(id) = world {
            params["contextId"] = json!(id);
        }
        if let Ok(answer) = run.call("Runtime.evaluate", params) {
            if answer.get("exceptionDetails").is_none() {
                if let Some(parsed) = answer["result"]["value"]
                    .as_str()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                {
                    read_out = Some(parsed);
                    page.reader = reader;
                    break;
                }
            }
        }
    }
    let out = read_out
        .ok_or_else(|| Failure::Render(format!("{}: the page could not be read", opts.url)))?;
    if page.final_url.is_empty() {
        page.final_url = opts.url.clone();
    }
    page.title = out["title"].as_str().unwrap_or("").to_string();
    page.text = out["text"].as_str().unwrap_or("").to_string();
    page.text_truncated = out["truncated"].as_bool().unwrap_or(false);
    page.html_bytes = out["html_bytes"].as_u64().unwrap_or(0) as usize;
    page.html = out["html"].as_str().map(str::to_string);
    page.html_truncated = out["html_truncated"].as_bool().unwrap_or(false);
    for pair in out["links"].as_array().into_iter().flatten() {
        if let (Some(text), Some(href)) = (pair[0].as_str(), pair[1].as_str()) {
            page.links.push((text.to_string(), href.to_string()));
        }
    }

    // A document the browser only shows the source of (JSON, XML, plain text) is read as the
    // text the server sent.
    if !is_html(&page.mime) {
        let body = run
            .call("Network.getResponseBody", json!({ "requestId": loader }))
            .map_err(Failure::Render)?;
        let text = body["body"].as_str().unwrap_or("");
        if body["base64Encoded"].as_bool() == Some(true) {
            return Err(Failure::NotText {
                mime: page.mime.clone(),
                url: page.final_url.clone(),
            });
        }
        let units: Vec<u16> = text.encode_utf16().collect();
        page.html_bytes = text.len();
        page.html = None;
        page.links.clear();
        page.text_truncated = units.len() > opts.max_chars;
        page.text = String::from_utf16_lossy(&units[..units.len().min(opts.max_chars)]);
    }

    if opts.want_outline {
        page.ax_nodes = run
            .call("Accessibility.getFullAXTree", json!({}))
            .ok()
            .map(|mut v| v["nodes"].take());
    }
    if opts.want_data {
        let wanted: Vec<String> = run
            .net
            .json
            .iter()
            .filter(|id| run.net.finished.contains(*id))
            .cloned()
            .collect();
        for id in wanted {
            let Ok(body) = run.call("Network.getResponseBody", json!({ "requestId": id })) else {
                continue;
            };
            let mut bytes = match (body["body"].as_str(), body["base64Encoded"].as_bool()) {
                (Some(text), Some(true)) => base64::engine::general_purpose::STANDARD
                    .decode(text)
                    .unwrap_or_default(),
                (Some(text), _) => text.as_bytes().to_vec(),
                _ => continue,
            };
            let truncated = bytes.len() > MAX_DATA_BYTES;
            bytes.truncate(MAX_DATA_BYTES);
            if let Some(seen) = run.net.responses.get(&id) {
                page.data.push(Captured {
                    url: seen.url.clone(),
                    status: seen.status,
                    body: bytes,
                    truncated,
                });
            }
        }
    }

    // What was read belongs to the document whose answer was checked above. A frame that went
    // to another document in between is not answered from two documents.
    if run.net.committed.as_deref() != Some(loader.as_str()) {
        return Err(Failure::Render(format!(
            "{}: the page went to another document while it was read",
            opts.url
        )));
    }

    let _ = run
        .cdp
        .send("Target.closeTarget", json!({ "targetId": target_id }), "");
    if let Some(id) = context_id {
        let _ = run.cdp.send(
            "Target.disposeBrowserContext",
            json!({ "browserContextId": id }),
            "",
        );
    }
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::cdp::Transport;
    use std::collections::VecDeque;
    use std::io;
    use std::sync::{Arc, Mutex};

    /// The other side of the protocol, scripted: every command the driver sends is handed to
    /// `react`, which returns the messages the browser would send back.
    type React = Box<dyn FnMut(&Value) -> Vec<Value>>;

    pub struct Script {
        queue: VecDeque<String>,
        react: React,
        sent: Arc<Mutex<Vec<Value>>>,
    }

    impl Script {
        pub fn new(
            react: impl FnMut(&Value) -> Vec<Value> + 'static,
        ) -> (Script, Arc<Mutex<Vec<Value>>>) {
            let sent = Arc::new(Mutex::new(Vec::new()));
            (
                Script {
                    queue: VecDeque::new(),
                    react: Box::new(react),
                    sent: sent.clone(),
                },
                sent,
            )
        }
    }

    impl Transport for Script {
        fn send(&mut self, text: &str) -> io::Result<()> {
            let command: Value = serde_json::from_str(text).unwrap();
            for message in (self.react)(&command) {
                self.queue.push_back(message.to_string());
            }
            self.sent.lock().unwrap().push(command);
            Ok(())
        }

        fn recv(&mut self, until: Instant) -> io::Result<Option<String>> {
            if let Some(message) = self.queue.pop_front() {
                return Ok(Some(message));
            }
            std::thread::sleep(
                until
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(20)),
            );
            Ok(None)
        }
    }

    const S: &str = "page-session";

    pub fn event(method: &str, params: Value) -> Value {
        json!({ "method": method, "params": params, "sessionId": S })
    }

    /// What a scripted browser serves for the address it is sent to.
    #[derive(Clone)]
    pub struct Served {
        pub status: u16,
        pub mime: &'static str,
        pub headers: Value,
        /// Events sent after the load event.
        pub extra: Vec<Value>,
        /// The text the page shows.
        pub text: &'static str,
    }

    impl Default for Served {
        fn default() -> Served {
            Served {
                status: 200,
                mime: "text/html",
                headers: json!({}),
                extra: vec![],
                text: "# Heading\nBody text.",
            }
        }
    }

    /// A browser that serves one document as described.
    pub fn browser(served: Served) -> impl FnMut(&Value) -> Vec<Value> {
        let mut extra = Some(served.extra.clone());
        move |command: &Value| {
            let id = command["id"].as_u64().unwrap();
            let reply = |result: Value| json!({ "id": id, "result": result });
            match command["method"].as_str().unwrap() {
                "Browser.getVersion" => vec![reply(json!({ "product": "Scripted/1.0" }))],
                "Target.createBrowserContext" => vec![reply(json!({ "browserContextId": "ctx" }))],
                "Target.createTarget" => vec![reply(json!({ "targetId": "target" }))],
                "Target.attachToTarget" => vec![reply(json!({ "sessionId": S }))],
                "Page.getFrameTree" => vec![reply(
                    json!({ "frameTree": { "frame": { "id": "frame", "loaderId": "L0", "url": "about:blank" } } }),
                )],
                "Page.navigate" => {
                    let url = command["params"]["url"].as_str().unwrap().to_string();
                    let mut out = vec![
                        event(
                            "Fetch.requestPaused",
                            json!({ "requestId": "f-doc", "frameId": "frame", "request": { "url": url }, "resourceType": "Document" }),
                        ),
                        event(
                            "Network.requestWillBeSent",
                            json!({ "requestId": "L1", "request": { "url": url }, "type": "Document" }),
                        ),
                        event(
                            "Network.responseReceived",
                            json!({ "requestId": "L1", "frameId": "frame", "type": "Document",
                                    "response": { "url": url, "status": served.status, "mimeType": served.mime, "headers": served.headers } }),
                        ),
                        event(
                            "Page.frameNavigated",
                            json!({ "frame": { "id": "frame", "loaderId": "L1", "url": url } }),
                        ),
                        reply(json!({ "frameId": "frame", "loaderId": "L1" })),
                        event("Network.loadingFinished", json!({ "requestId": "L1" })),
                        event("Page.domContentEventFired", json!({})),
                        event("Page.loadEventFired", json!({})),
                    ];
                    out.extend(extra.take().unwrap_or_default());
                    out
                }
                "Page.createIsolatedWorld" => vec![reply(json!({ "executionContextId": 7 }))],
                "Runtime.evaluate"
                    if command["params"]["expression"]
                        .as_str()
                        .unwrap()
                        .starts_with("!!document.querySelector") =>
                {
                    vec![reply(
                        json!({ "result": { "type": "boolean", "value": true } }),
                    )]
                }
                "Runtime.evaluate" => {
                    assert_eq!(
                        command["params"]["contextId"], 7,
                        "the page is read in a world of its own"
                    );
                    let wants_html = command["params"]["expression"]
                        .as_str()
                        .unwrap()
                        .contains("const WANT_HTML = true");
                    let mut value = json!({
                        "url": "http://example.org/final", "title": "A title", "text": served.text, "truncated": false,
                        "links": [["Next", "http://example.org/next"], ["About us", "http://example.org/about"]], "html_bytes": 46
                    });
                    if wants_html {
                        value["html"] = json!("<!DOCTYPE html>\n<html><body>Body</body></html>");
                        value["html_truncated"] = json!(false);
                    }
                    vec![reply(
                        json!({ "result": { "type": "string", "value": value.to_string() } }),
                    )]
                }
                "Accessibility.getFullAXTree" => vec![reply(json!({ "nodes": [
                    { "nodeId": "1", "role": { "value": "RootWebArea" }, "name": { "value": "A title" }, "childIds": ["2", "3"] },
                    { "nodeId": "2", "role": { "value": "heading" }, "name": { "value": "Heading" }, "parentId": "1",
                      "properties": [{ "name": "level", "value": { "value": 1 } }], "childIds": ["4"] },
                    { "nodeId": "4", "role": { "value": "StaticText" }, "name": { "value": "Heading" }, "parentId": "2" },
                    { "nodeId": "3", "ignored": true, "role": { "value": "generic" }, "parentId": "1", "childIds": ["5"] },
                    { "nodeId": "5", "role": { "value": "link" }, "name": { "value": "Next" }, "parentId": "3" }
                ] }))],
                "Network.getResponseBody" => match command["params"]["requestId"].as_str().unwrap()
                {
                    "X1" => vec![reply(
                        json!({ "body": "{\"n\":1}", "base64Encoded": false }),
                    )],
                    "L1" if served.mime == "application/pdf" => {
                        vec![reply(json!({ "body": "JVBERi0=", "base64Encoded": true }))]
                    }
                    "L1" => vec![reply(
                        json!({ "body": "{\"doc\":true}", "base64Encoded": false }),
                    )],
                    _ => vec![
                        json!({ "id": id, "error": { "message": "No resource with given identifier found" } }),
                    ],
                },
                _ => vec![reply(json!({}))],
            }
        }
    }

    thread_local! {
        /// The hosts the page reader approved in the current test.
        pub static APPROVED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    pub fn options(url: &str) -> Options {
        APPROVED.with(|a| a.borrow_mut().clear());
        Options {
            url: url.into(),
            settle: Duration::from_millis(600),
            max_chars: 1 << 20,
            want_html: false,
            want_outline: false,
            want_data: false,
            wait_selector: String::new(),
            policy: Policy::default(),
            approve: Box::new(|host| APPROVED.with(|a| a.borrow_mut().push(host.to_string()))),
        }
    }

    fn deadline() -> Instant {
        Instant::now() + Duration::from_secs(20)
    }

    /// Reads a page and hands back the page alone, as most tests want it.
    fn read(cdp: &mut Cdp, opts: &Options, deadline: Instant) -> Result<Page, Failure> {
        let mut page = Page::default();
        super::read(cdp, opts, deadline, &mut page).map(|()| page)
    }

    fn sent_with<'a>(sent: &'a [Value], method: &str) -> Vec<&'a Value> {
        sent.iter().filter(|c| c["method"] == method).collect()
    }

    pub fn json_request(id: &str, url: &str) -> Vec<Value> {
        vec![
            event(
                "Network.requestWillBeSent",
                json!({ "requestId": id, "request": { "url": url }, "type": "XHR" }),
            ),
            event(
                "Network.responseReceived",
                json!({ "requestId": id, "type": "XHR", "response": { "url": url, "status": 200, "mimeType": "application/json; charset=utf-8" } }),
            ),
            event("Network.loadingFinished", json!({ "requestId": id })),
        ]
    }

    #[test]
    fn a_page_is_read_with_its_status_and_every_request_is_answered() {
        let paused = |id: &str, url: &str, kind: &str| {
            event(
                "Fetch.requestPaused",
                json!({ "requestId": id, "frameId": "frame", "request": { "url": url }, "resourceType": kind }),
            )
        };
        let mut extra = vec![paused("f-x", "http://api.example.org/api/items", "XHR")];
        extra.extend(json_request("X1", "http://api.example.org/api/items"));
        extra.extend([
            event(
                "Network.webSocketCreated",
                json!({ "requestId": "W1", "url": "wss://live.example.org/feed" }),
            ),
            event(
                "Network.webSocketCreated",
                json!({ "requestId": "W2", "url": "ws://10.0.0.9/feed" }),
            ),
            paused("f-img", "http://images.example.org/logo.png", "Image"),
            paused("f-priv", "http://10.0.0.7/admin", "Fetch"),
            paused("f-meta", "http://169.254.169.254/latest/meta-data/", "XHR"),
            paused("f-file", "file:///etc/passwd", "Fetch"),
            paused("f-data", "data:text/plain,hi", "Fetch"),
            event(
                "Page.javascriptDialogOpening",
                json!({ "message": "hello" }),
            ),
        ]);
        let (script, sent) = Script::new(browser(Served {
            extra,
            ..Served::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let mut opts = options("http://example.org/start");
        opts.want_data = true;
        opts.want_outline = true;
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!(
            (page.status, page.final_url.as_str(), page.title.as_str()),
            (200, "http://example.org/start", "A title")
        );
        assert_eq!(page.text, "# Heading\nBody text.");
        assert_eq!(page.links.len(), 2);
        assert_eq!(
            (page.product.as_str(), page.settled, page.selector),
            ("Scripted/1.0", "quiet", "")
        );
        assert_eq!(page.data.len(), 1);
        assert_eq!(
            (page.data[0].url.as_str(), page.data[0].body.as_slice()),
            ("http://api.example.org/api/items", b"{\"n\":1}".as_slice())
        );
        // Only the hosts of requests that were let through are approved for the proxy: no host
        // of a skipped or refused request, and no host of a socket, which is not a request the
        // reader holds.
        APPROVED.with(|a| assert_eq!(*a.borrow(), ["example.org", "api.example.org"]));
        assert_eq!(
            (page.requests, page.skipped, page.refused.len()),
            (7, 1, 3),
            "{:?}",
            page.refused
        );
        assert!(page.ax_nodes.is_some() && page.html.is_none());

        let sent = sent.lock().unwrap();
        let continued: Vec<&str> = sent_with(&sent, "Fetch.continueRequest")
            .iter()
            .map(|c| c["params"]["requestId"].as_str().unwrap())
            .collect();
        assert_eq!(continued, ["f-doc", "f-x", "f-data"]);
        let failed: Vec<(&str, &str)> = sent_with(&sent, "Fetch.failRequest")
            .iter()
            .map(|c| {
                (
                    c["params"]["requestId"].as_str().unwrap(),
                    c["params"]["errorReason"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            failed,
            [
                ("f-img", "BlockedByClient"),
                ("f-priv", "AddressUnreachable"),
                ("f-meta", "AddressUnreachable"),
                ("f-file", "AddressUnreachable")
            ]
        );
        assert_eq!(
            sent_with(&sent, "Page.handleJavaScriptDialog")[0]["params"]["accept"],
            false
        );
        // The page ran in a context made for it, and both were closed.
        assert_eq!(
            sent_with(&sent, "Target.createTarget")[0]["params"]["browserContextId"],
            "ctx"
        );
        assert_eq!(sent_with(&sent, "Target.closeTarget").len(), 1);
        assert_eq!(sent_with(&sent, "Target.disposeBrowserContext").len(), 1);
        // Every command to the page carries its session.
        assert!(sent
            .iter()
            .filter(|c| c["method"].as_str().unwrap().starts_with("Fetch."))
            .all(|c| c["sessionId"] == S));
    }

    #[test]
    fn what_was_not_asked_for_is_not_fetched_from_the_browser() {
        let (script, sent) = Script::new(browser(Served {
            extra: json_request("X1", "http://example.org/api"),
            ..Served::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
        assert!(page.data.is_empty() && page.ax_nodes.is_none());
        let sent = sent.lock().unwrap();
        assert!(
            sent_with(&sent, "Network.getResponseBody").is_empty()
                && sent_with(&sent, "Accessibility.getFullAXTree").is_empty()
        );
    }

    #[test]
    fn a_refusal_by_the_page_is_its_status_and_nothing_is_read() {
        for status in [403u16, 404, 429, 500] {
            let served = Served {
                status,
                headers: json!({ "Retry-After": "120" }),
                ..Served::default()
            };
            let (script, sent) = Script::new(browser(served));
            let mut cdp = Cdp::new(Box::new(script));
            let mut page = Page::default();
            let got = super::read(
                &mut cdp,
                &options("http://example.org/gone"),
                deadline(),
                &mut page,
            );
            match got {
                Err(Failure::Status {
                    status: got,
                    url,
                    retry_after,
                }) => assert_eq!(
                    (got, url.as_str(), retry_after),
                    (status, "http://example.org/gone", 120)
                ),
                other => panic!("status {status}: {other:?}"),
            }
            assert!(
                sent_with(&sent.lock().unwrap(), "Runtime.evaluate").is_empty(),
                "the refused page was read"
            );
            // What the run saw is kept for the trace, though nothing was read from the page.
            assert_eq!(
                (page.product.as_str(), page.settled, page.requests),
                ("Scripted/1.0", "quiet", 1)
            );
            assert!(page.text.is_empty());
        }
    }

    #[test]
    fn the_status_is_that_of_the_document_the_frame_ends_on() {
        // The first document loads, then its script sends the frame to a second one that answers 404.
        let extra = vec![
            event(
                "Fetch.requestPaused",
                json!({ "requestId": "f-2", "frameId": "frame", "request": { "url": "http://example.org/moved" }, "resourceType": "Document" }),
            ),
            event(
                "Network.requestWillBeSent",
                json!({ "requestId": "L2", "request": { "url": "http://example.org/moved" }, "type": "Document" }),
            ),
            event(
                "Network.responseReceived",
                json!({ "requestId": "L2", "frameId": "frame", "type": "Document", "response": { "url": "http://example.org/moved", "status": 404, "mimeType": "text/html" } }),
            ),
            event(
                "Page.frameNavigated",
                json!({ "frame": { "id": "frame", "loaderId": "L2", "url": "http://example.org/moved" } }),
            ),
            event("Network.loadingFinished", json!({ "requestId": "L2" })),
            event("Page.loadEventFired", json!({})),
        ];
        let (script, _) = Script::new(browser(Served {
            extra,
            ..Served::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        match read(&mut cdp, &options("http://example.org/start"), deadline()) {
            Err(Failure::Status { status, url, .. }) => {
                assert_eq!((status, url.as_str()), (404, "http://example.org/moved"))
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_document_the_browser_shows_the_source_of_is_read_as_the_server_sent_it() {
        let (script, _) = Script::new(browser(Served {
            mime: "application/json",
            ..Served::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(
            &mut cdp,
            &options("http://example.org/data.json"),
            deadline(),
        )
        .unwrap();
        assert_eq!(
            (page.text.as_str(), page.mime.as_str(), page.links.len()),
            ("{\"doc\":true}", "application/json", 0)
        );

        let (script, _) = Script::new(browser(Served {
            mime: "application/pdf",
            ..Served::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        match read(
            &mut cdp,
            &options("http://example.org/paper.pdf"),
            deadline(),
        ) {
            Err(Failure::NotText { mime, .. }) => assert_eq!(mime, "application/pdf"),
            other => panic!("{other:?}"),
        }
    }

    /// A browser whose navigation fails after the events given.
    fn failing(error: &'static str, before: Vec<Value>) -> impl FnMut(&Value) -> Vec<Value> {
        let mut before = Some(before);
        move |command: &Value| {
            let id = command["id"].as_u64().unwrap();
            match command["method"].as_str().unwrap() {
                "Target.attachToTarget" => vec![json!({ "id": id, "result": { "sessionId": S } })],
                "Page.getFrameTree" => vec![
                    json!({ "id": id, "result": { "frameTree": { "frame": { "id": "frame" } } } }),
                ],
                "Page.navigate" => {
                    let mut out = before.take().unwrap_or_default();
                    out.push(json!({ "id": id, "result": { "frameId": "frame", "loaderId": "L1", "errorText": error } }));
                    out
                }
                _ => vec![json!({ "id": id, "result": {} })],
            }
        }
    }

    #[test]
    fn a_navigation_that_fails_says_where_it_was_going() {
        let (script, _) = Script::new(failing("net::ERR_SOCKS_CONNECTION_FAILED", vec![]));
        let mut cdp = Cdp::new(Box::new(script));
        match read(&mut cdp, &options("http://example.org/x"), deadline()) {
            Err(Failure::Navigation {
                error,
                url,
                refused,
            }) => {
                assert_eq!(
                    (error.as_str(), url.as_str(), refused),
                    (
                        "net::ERR_SOCKS_CONNECTION_FAILED",
                        "http://example.org/x",
                        false
                    )
                )
            }
            other => panic!("{other:?}"),
        }

        // A redirect to an address the driver refuses: the failure names the refused address.
        let before = vec![
            event(
                "Fetch.requestPaused",
                json!({ "requestId": "f-1", "frameId": "frame", "request": { "url": "http://example.org/x" }, "resourceType": "Document" }),
            ),
            event(
                "Fetch.requestPaused",
                json!({ "requestId": "f-2", "frameId": "frame", "request": { "url": "http://192.168.0.1/admin" }, "resourceType": "Document" }),
            ),
        ];
        let (script, sent) = Script::new(failing("net::ERR_ADDRESS_UNREACHABLE", before));
        let mut cdp = Cdp::new(Box::new(script));
        match read(&mut cdp, &options("http://example.org/x"), deadline()) {
            Err(Failure::Navigation { url, refused, .. }) => {
                assert_eq!((url.as_str(), refused), ("http://192.168.0.1/admin", true))
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            sent_with(&sent.lock().unwrap(), "Fetch.failRequest").len(),
            1
        );

        // An empty 404 and a download both fail the navigation; the document's answer says which.
        let response = |status: u16, mime: &str| {
            vec![event(
                "Network.responseReceived",
                json!({ "requestId": "L1", "frameId": "frame", "type": "Document", "response": { "url": "http://example.org/x", "status": status, "mimeType": mime } }),
            )]
        };
        let (script, _) = Script::new(failing(
            "net::ERR_HTTP_RESPONSE_CODE_FAILURE",
            response(404, "text/html"),
        ));
        let mut cdp = Cdp::new(Box::new(script));
        assert!(matches!(
            read(&mut cdp, &options("http://example.org/x"), deadline()),
            Err(Failure::Status { status: 404, .. })
        ));
        let (script, _) = Script::new(failing(
            "net::ERR_ABORTED",
            response(200, "application/pdf"),
        ));
        let mut cdp = Cdp::new(Box::new(script));
        assert!(matches!(
            read(&mut cdp, &options("http://example.org/x"), deadline()),
            Err(Failure::NotText { .. })
        ));
    }

    #[test]
    fn a_page_that_never_goes_quiet_is_read_when_its_time_is_up() {
        // A request that stays open, as a long poll does.
        let extra = vec![event(
            "Network.requestWillBeSent",
            json!({ "requestId": "poll", "request": { "url": "http://example.org/poll" }, "type": "Fetch" }),
        )];
        let (script, _) = Script::new(browser(Served {
            extra,
            ..Served::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let started = Instant::now();
        let page = read(&mut cdp, &options("http://example.org/live"), deadline()).unwrap();
        assert_eq!(page.settled, "settle_time");
        assert!(
            started.elapsed() >= Duration::from_millis(600)
                && started.elapsed() < Duration::from_secs(5)
        );
    }

    #[test]
    fn a_selector_is_waited_for_and_reported() {
        let (script, sent) = Script::new(browser(Served::default()));
        let mut cdp = Cdp::new(Box::new(script));
        let mut opts = options("http://example.org/app");
        opts.wait_selector = "main > article[data-id=\"7\"]".into();
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!(page.selector, "found");
        let sent = sent.lock().unwrap();
        let probe = sent_with(&sent, "Runtime.evaluate")[0]["params"]["expression"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(
            probe,
            "!!document.querySelector(\"main > article[data-id=\\\"7\\\"]\")"
        );
    }

    #[test]
    fn a_frame_that_ends_on_a_document_no_server_answered_is_a_failure() {
        // The page sends the frame to a private address: the request is refused here, and the
        // engine shows its own page for the address it could not load.
        let refused = vec![
            event(
                "Fetch.requestPaused",
                json!({ "requestId": "f-2", "frameId": "frame", "request": { "url": "http://10.0.0.1/secret" }, "resourceType": "Document" }),
            ),
            event(
                "Network.requestWillBeSent",
                json!({ "requestId": "L2", "frameId": "frame", "request": { "url": "http://10.0.0.1/secret" }, "type": "Document" }),
            ),
            event(
                "Network.loadingFailed",
                json!({ "requestId": "L2", "errorText": "net::ERR_ADDRESS_UNREACHABLE" }),
            ),
            event(
                "Page.frameNavigated",
                json!({ "frame": { "id": "frame", "loaderId": "L2", "url": "chrome-error://chromewebdata/", "unreachableUrl": "http://10.0.0.1/secret" } }),
            ),
            event("Page.domContentEventFired", json!({})),
            event("Page.loadEventFired", json!({})),
        ];
        let (script, sent) = Script::new(browser(Served {
            extra: refused,
            ..Served::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let got = read(&mut cdp, &options("http://example.org/start"), deadline());
        match got {
            Err(Failure::Navigation {
                error,
                url,
                refused,
            }) => assert_eq!(
                (error.as_str(), url.as_str(), refused),
                (
                    "net::ERR_ADDRESS_UNREACHABLE",
                    "http://10.0.0.1/secret",
                    true
                )
            ),
            other => panic!("the engine's own page was read as the page: {other:?}"),
        }
        assert!(
            sent_with(&sent.lock().unwrap(), "Runtime.evaluate").is_empty(),
            "nothing is read from a document no server answered"
        );

        // An address that was let through and did not answer: the same, told apart by `refused`.
        let dead = vec![
            event(
                "Fetch.requestPaused",
                json!({ "requestId": "f-2", "frameId": "frame", "request": { "url": "http://example.org:81/gone" }, "resourceType": "Document" }),
            ),
            event(
                "Network.requestWillBeSent",
                json!({ "requestId": "L2", "frameId": "frame", "request": { "url": "http://example.org:81/gone" }, "type": "Document" }),
            ),
            event(
                "Network.loadingFailed",
                json!({ "requestId": "L2", "errorText": "net::ERR_SOCKS_CONNECTION_FAILED" }),
            ),
            event(
                "Page.frameNavigated",
                json!({ "frame": { "id": "frame", "loaderId": "L2", "url": "chrome-error://chromewebdata/", "unreachableUrl": "http://example.org:81/gone" } }),
            ),
            event("Page.loadEventFired", json!({})),
        ];
        let (script, _) = Script::new(browser(Served {
            extra: dead,
            ..Served::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        match read(&mut cdp, &options("http://example.org/start"), deadline()) {
            Err(Failure::Navigation {
                error,
                url,
                refused,
            }) => assert_eq!(
                (error.as_str(), url.as_str(), refused),
                (
                    "net::ERR_SOCKS_CONNECTION_FAILED",
                    "http://example.org:81/gone",
                    false
                )
            ),
            other => panic!("{other:?}"),
        }

        // A document the page made up, with no load behind it at all.
        let made_up = vec![
            event(
                "Page.frameNavigated",
                json!({ "frame": { "id": "frame", "loaderId": "L2", "url": "about:blank" } }),
            ),
            event("Page.loadEventFired", json!({})),
        ];
        let (script, _) = Script::new(browser(Served {
            extra: made_up,
            ..Served::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        assert!(matches!(
            read(&mut cdp, &options("http://example.org/start"), deadline()),
            Err(Failure::Navigation { refused: true, .. })
        ));
    }

    #[test]
    fn a_frame_that_moves_on_while_it_is_read_is_not_answered_from_two_documents() {
        let mut inner = browser(Served::default());
        let (script, _) = Script::new(move |command: &Value| {
            let mut out = inner(command);
            // The frame commits another document after its answer was checked and before the
            // reader runs.
            if command["method"] == "Page.createIsolatedWorld" {
                out.insert(
                    0,
                    event(
                        "Page.frameNavigated",
                        json!({ "frame": { "id": "frame", "loaderId": "L9", "url": "chrome-error://chromewebdata/" } }),
                    ),
                );
            }
            out
        });
        let mut cdp = Cdp::new(Box::new(script));
        match read(&mut cdp, &options("http://example.org/start"), deadline()) {
            Err(Failure::Render(text)) => assert!(text.contains("another document"), "{text}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_address_that_does_not_answer_in_time_is_a_timeout() {
        let mut inner = browser(Served::default());
        let (script, _) = Script::new(move |command: &Value| {
            // The engine answers a navigation when the address has. This one never does.
            if command["method"] == "Page.navigate" {
                return vec![];
            }
            inner(command)
        });
        let mut cdp = Cdp::new(Box::new(script));
        let soon = Instant::now() + Duration::from_millis(400);
        assert!(matches!(
            read(&mut cdp, &options("http://example.org/slow"), soon),
            Err(Failure::Timeout(_))
        ));
    }

    #[test]
    fn the_engines_own_text_is_the_fallback_and_is_named() {
        let mut inner = browser(Served::default());
        let (script, sent) = Script::new(move |command: &Value| {
            let reading = command["method"] == "Runtime.evaluate"
                && command["params"]["expression"]
                    .as_str()
                    .is_some_and(|e| e.contains("const WANT_HTML"));
            if reading {
                // The driver's reader throws on this page.
                let id = command["id"].as_u64().unwrap();
                return vec![json!({ "id": id, "result": {
                    "result": { "type": "object", "subtype": "error" },
                    "exceptionDetails": { "text": "Uncaught RangeError" } } })];
            }
            inner(command)
        });
        let mut cdp = Cdp::new(Box::new(script));
        let mut opts = options("http://example.org/start");
        opts.want_html = true;
        opts.max_chars = 4096;
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!((page.reader, page.html.is_none()), ("fallback", true));
        let sent = sent.lock().unwrap();
        let asked: Vec<&str> = sent_with(&sent, "Runtime.evaluate")
            .iter()
            .map(|c| c["params"]["expression"].as_str().unwrap())
            .collect();
        assert_eq!(asked.len(), 2);
        // The fallback is held to the same limit as the reader.
        assert!(asked[1].contains("t.slice(0, 4096 - 1)"), "{}", asked[1]);

        let (script, _) = Script::new(browser(Served::default()));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
        assert_eq!(page.reader, "script");
    }

    #[test]
    fn media_types_are_told_apart_by_their_type() {
        assert!(
            is_html("text/html; charset=utf-8") && is_html("") && is_html("application/xhtml+xml")
        );
        assert!(
            !is_html("application/xml") && !is_html("text/plain") && !is_html("application/json")
        );
        assert!(
            is_json("application/json")
                && is_json("application/ld+json; charset=utf-8")
                && is_json("text/json")
        );
        assert!(!is_json("text/html") && !is_json("application/jsonp"));
    }
}
