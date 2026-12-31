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
/// How long a document may take to answer, and to fire its load event. The unit tests do not wait
/// as long.
const LOAD_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 30 });
/// How long one protocol command may take to be answered.
const CALL_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 20 });
/// How often a selector that is waited for is looked for, and the page's timers looked at.
const PROBE_EVERY: Duration = Duration::from_millis(100);
/// How long a page may take to answer a question of the wait. A page whose scripts keep it busy
/// for longer is taken to be as it was at the last look.
const LOOK_TIMEOUT: Duration = Duration::from_secs(1);
/// A timer of the page is counted when its delay is at least `TIMER_FLOOR`, the quiet period: a
/// shorter one runs inside the quiet period that follows whatever set it.
const TIMER_FLOOR: Duration = QUIET;
/// A timer with a longer delay is not counted, nor one down a chain of timers whose delays add
/// up to more.
const TIMER_CAP: Duration = Duration::from_secs(5);
/// How far down a chain of timers that set timers the count goes.
const TIMER_DEPTH: u32 = 2;
/// How long a page that does not go quiet is waited for after its last counted timer ran and
/// the requests that began as it ran were answered.
const TIMER_GRACE: Duration = Duration::from_secs(2);
/// How many times a page may send its frame on: as often as the keeper follows a redirect for one
/// fetch.
const MAX_MOVES: usize = 5;
/// How often an address is loaded before a page's move to it is not followed. A page that sets a
/// cookie and loads itself again needs the second load; one that asks for a third would go on.
const MAX_LOADS: usize = 2;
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
    /// The longest wait after the load event while a timer the page set is still to run, or a
    /// request that began as one ran has no answer yet: never less than `settle`, and equal to
    /// it when the caller named the wait.
    pub deferred: Duration,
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
    /// How long the wait after the load event was.
    pub waited: Duration,
    /// What became of the work the page had put off with a timer: empty when it had no timer
    /// that counts, `done` when all of them ran and the requests that began as they ran were
    /// answered, `unfinished` when the wait ended first.
    pub deferred: &'static str,
    /// From the load event to the last moment that work was seen going on.
    pub deferred_for: Duration,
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
    /// How many requests were let through, and how many were skipped.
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
    /// The page sent its frame on more often than the driver follows. `url` is where it was to go
    /// next.
    Astray {
        url: String,
    },
    /// The address serves something this driver does not read.
    NotText {
        mime: String,
        url: String,
    },
    Timeout(String),
    /// The selector that was to be waited for is not one the engine takes.
    Selector(String),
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

/// A request for a document of the top frame.
#[derive(Default)]
struct Asked {
    /// The addresses it went to, its own and those of redirects, without one a form was posted
    /// to. It has an address once, however often it comes by it.
    addresses: Vec<String>,
    /// Whether it posts a form.
    posts: bool,
    /// Whether it came to no document: it was given up or failed, or its answer was one the
    /// engine shows nothing for, such as a download.
    over: bool,
}

/// What a frame inside the page has asked for. Its text is not read, so a plain count of the
/// requests that were let through holds it to the numbers of the top frame.
#[derive(Default)]
struct Inner {
    documents: usize,
    loads: HashMap<String, usize>,
}

impl Inner {
    /// Whether the frame may ask for one more document, which is counted when it may. A redirect
    /// and a form that is posted are held to the number of documents alone, and the form is no
    /// load of its address.
    fn follows(&mut self, url: &str, hop: bool, posts: bool) -> bool {
        let loaded = self.loads.entry(url.to_string()).or_default();
        if self.documents > MAX_MOVES || (!hop && !posts && *loaded >= MAX_LOADS) {
            return false;
        }
        self.documents += 1;
        *loaded += usize::from(!posts);
        true
    }
}

/// Who asked for a document that the top frame is on its way to.
#[derive(Clone, Copy, PartialEq)]
enum Asker {
    /// The page that is there. When it asked for itself, that was let through.
    Page,
    /// The page that is there, for itself, and nothing is decided yet.
    Itself,
    /// The page before it, as it was being left.
    Before,
    /// The driver, which loads a page again that has a reason.
    Driver,
}

/// A document that the top frame is on its way to.
struct Move {
    /// The request for it, or nothing while the engine has not begun a load the driver ordered.
    id: String,
    began: Instant,
    asker: Asker,
}

impl Move {
    /// Whether this is a request of the page for itself that the engine is about to hold, or to
    /// give up for the next one. It never holds one that the page's own service worker answers.
    /// That one stays open, and the document it brings takes the frame.
    fn will_be_given_up(&self) -> bool {
        self.asker == Asker::Itself && self.began.elapsed() < QUIET
    }
}

struct Net {
    /// The page's top frame.
    frame: String,
    /// The requests that have begun and not ended, with when each began.
    in_flight: HashMap<String, Instant>,
    /// The requests that no document makes, such as the one for a worker's script. The page may be
    /// told neither of the answer to one nor of its end.
    apart: HashSet<String>,
    finished: HashSet<String>,
    responses: HashMap<String, Seen>,
    json: Vec<String>,
    /// The document the top frame shows, by the id of the request that loaded it.
    committed: Option<String>,
    /// The address it shows there, without a fragment: its own, or one its scripts put in place
    /// of it. A page that loads itself again asks for this one.
    address: String,
    /// The address the engine could not load, when the frame shows its error page for it.
    unreachable: Option<String>,
    /// The requests for a document of the top frame, and the engine's word on the last that failed.
    document_requests: HashMap<String, Asked>,
    document_error: Option<String>,
    /// The latest document response of the top frame.
    last_document: Option<String>,
    /// Where the latest document request of the top frame went, and whether the guard refused it.
    /// A move that was not followed is not one of them.
    document_url: String,
    document_refused: bool,
    /// Whether the document the frame shows is the answer to a form that was posted. It is not
    /// what a load of its address brings.
    posted: bool,
    /// The addresses that brought the documents the top frame has shown, those of redirects
    /// included, each as often as it did.
    loads: Vec<String>,
    /// How often the page sent the frame on.
    moves: usize,
    /// Where the page wanted to go when it had sent its frame on too often.
    astray: Option<String>,
    /// The address the page shows and asked for again while it was held for its timers only. The
    /// request was given up, and the wait has yet to ask the page whether it had a reason.
    again: Option<String>,
    /// The moves the frame is making, in the order they were asked for. The engine gives one up
    /// for the next, but not when it is about to show its document. A move ends when a document
    /// that was asked for no earlier is there, or when its request is over.
    moving: Vec<Move>,
    /// Whether the wait is over: the frame stays where it is while the page is read.
    reading: bool,
    /// The frames inside the page, by their id.
    inner: HashMap<String, Inner>,
    nav_started: Instant,
    last: Option<Instant>,
    /// When the document's first load event came, and when the one did that the wait counts from.
    first_loaded: Option<Instant>,
    loaded: Option<Instant>,
    dom_ready: bool,
    gone: Option<String>,
    requests: usize,
    skipped: usize,
    refused: Vec<String>,
}

impl Net {
    /// Whether the page has sent its frame on as often as it may, for a move to `url` that
    /// `loads` the address and does not post a form to it.
    fn moved_enough(&self, url: &str, loads: bool) -> bool {
        let loaded = self.loads.iter().filter(|a| *a == url).count();
        self.moves >= MAX_MOVES || (loads && loaded + self.coming(url) >= MAX_LOADS)
    }

    /// How many documents are on their way that `url` brings.
    fn coming(&self, url: &str) -> usize {
        self.moving
            .iter()
            .filter_map(|on| self.document_requests.get(&on.id))
            .filter(|asked| asked.addresses.iter().any(|a| a == url))
            .count()
    }

    /// Whether a load of `url` is the page loading itself again.
    fn shows(&self, url: &str) -> bool {
        !self.posted && self.address == url
    }

    /// Names a request that was not let through in the trace, once for each reason.
    fn note(&mut self, why: String) {
        if self.refused.len() < MAX_REFUSED && !self.refused.contains(&why) {
            self.refused.push(why);
        }
    }
}

/// What the driver knows of the timers the page has set, from its looks at the count that
/// `timers.js` keeps in the page, and of the requests that began as one of them ran.
#[derive(Default)]
struct Timers {
    /// When the last look at this document was answered. The first answer gives the number of
    /// timers that had run before the driver began to look.
    looked_at: Option<Instant>,
    /// Whether a counted timer was still to run at the last look.
    pending: bool,
    /// How many counted timers had run at the last look.
    fired: u64,
    /// The name the document gave itself at the last look.
    document: Value,
    /// The requests that began as a counted timer ran and have no answer yet. The driver takes
    /// them for what the timer's callback asked for; the time they began is all it has to go by.
    owed: HashSet<String>,
    /// Until when a request that begins is taken for one of those.
    owed_until: Option<Instant>,
    /// When a look last found that a counted timer had run since the look before, or one of
    /// those requests was last answered.
    done_at: Option<Instant>,
    /// When a counted timer was last seen still to run or just run, or one of those requests
    /// was last answered.
    seen_at: Option<Instant>,
    /// Whether the count has been closed to timers that no counted timer's callback set.
    closed: bool,
    /// Whether the page would have been read by now but for its timers.
    held: bool,
    /// Whether an earlier document of this fetch was held for its timers. The timers of the
    /// documents after it are not counted.
    spent: bool,
}

impl Timers {
    /// Whether a counted timer is still to run, or a request that began as one ran has no
    /// answer yet.
    fn unfinished(&self) -> bool {
        self.pending || !self.owed.is_empty()
    }

    /// A request was answered, or failed without an answer. When it began as a counted timer ran,
    /// that is when the timer's work was last seen. The answer is what is waited for and not
    /// the end of the request: the engine reports no end for a request whose body the page does
    /// not read, and the body of one it does read has the grace that follows.
    fn request_answered(&mut self, id: &str, now: Instant) {
        if self.owed.remove(id) {
            self.done_at = Some(now);
            self.seen_at = Some(now);
        }
    }
}

/// How the wait after the load event went.
struct Wait {
    settled: &'static str,
    selector: &'static str,
    waited: Duration,
    deferred: &'static str,
    deferred_for: Duration,
}

struct Run<'a> {
    cdp: &'a mut Cdp,
    session: String,
    policy: Policy,
    approve: &'a dyn Fn(&str),
    net: Net,
    timers: Timers,
    deadline: Instant,
    /// How long after its first load event a page may write itself anew and be waited for from
    /// the start: the time a page has to go quiet.
    rewrite: Duration,
}

/// What the driver does with one request of the page.
enum Verdict {
    /// Let it through. The host is named when the request leaves the browser.
    Go(Option<String>),
    Skip,
    Refuse(String),
    /// Do not follow the page's move: the frame stays on the document it shows. The text is for
    /// the trace, and there is none yet for a move the wait has still to decide on.
    Stay(Option<String>),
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

/// Whether a request for a document posts a form. That sends its address something new, whatever
/// the address was asked for before.
fn posts_a_form(request: &Value) -> bool {
    request["method"]
        .as_str()
        .is_some_and(|method| method != "GET")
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
                // The same request as the `Network` events call it.
                let by = text(&params["networkId"]);
                let url = text(&params["request"]["url"]);
                let kind = params["resourceType"].as_str().unwrap_or("");
                let frame = text(&params["frameId"]);
                let document = kind == "Document" && frame == self.net.frame;
                let inside = kind == "Document" && !document;
                // The page gave this one up for its next, and the engine holds it only now. It is
                // no move any more.
                let over = document && self.net.document_requests.get(&by).is_some_and(|r| r.over);
                // Once the frame shows a document, a request for another is the page sending it
                // on, unless it is the next hop of a redirect.
                let later = document && self.net.committed.is_some();
                let hop = params["redirectedRequestId"].as_str().is_some();
                let moves = later && !hop;
                let posts = posts_a_form(&params["request"]);
                let loads = moves && !posts;
                let mut moving = self.net.moving.iter();
                let asker = moving.find(|on| on.id == by).map(|on| on.asker);
                let verdict = match judge(&url, kind, self.policy) {
                    // A frame inside the page can load itself again as well, and the load event
                    // of the page waits for it.
                    Verdict::Go(_)
                        if inside
                            && !self
                                .net
                                .inner
                                .entry(frame)
                                .or_default()
                                .follows(&url, hop, posts) =>
                    {
                        Verdict::Stay(Some(format!("{url}: not followed in a frame of the page")))
                    }
                    _ if over => Verdict::Stay(None),
                    _ if later && self.net.reading => {
                        Verdict::Stay(Some(format!("{url}: not followed while the page was read")))
                    }
                    Verdict::Go(_) if moves && self.net.moved_enough(&url, loads) => {
                        // A page that is there and only loads itself again is read as it
                        // stands. One that wants to go elsewhere is not at its end. Neither is
                        // one that asks before it has been parsed: the engine leaves off reading
                        // a document at the script that sends the frame on, so what is there is
                        // a part of the page. No load event follows for a page that asked before
                        // it had one, so the wait starts here. When it was the page before that
                        // asked, the one that is there goes on loading; and when the address is
                        // on its way already, the frame goes on to that.
                        let coming = loads && self.net.coming(&url) > 0;
                        let again = loads && self.net.shows(&url);
                        if coming || (again && asker == Some(Asker::Before)) {
                            Verdict::Stay(Some(format!("{url}: not loaded again")))
                        } else if again && (self.net.loaded.is_some() || self.net.dom_ready) {
                            self.net.loaded.get_or_insert(now);
                            Verdict::Stay(Some(format!("{url}: not loaded again")))
                        } else {
                            self.net.astray = Some(url.clone());
                            Verdict::Stay(Some(format!("{url}: not followed")))
                        }
                    }
                    // The page would have been read by now but for its timers. Whether it is
                    // loaded again depends on what it says, and the engine puts no question to a
                    // page that is on its way to another document: so its request is given up,
                    // and the wait asks. A load that was ordered takes the place of what the page
                    // asks for meanwhile.
                    Verdict::Go(_)
                        if loads
                            && self.timers.held
                            && asker != Some(Asker::Driver)
                            && self.net.shows(&url) =>
                    {
                        if !self.net.moving.iter().any(|on| on.asker == Asker::Driver) {
                            self.net.again = Some(url.clone());
                        }
                        Verdict::Stay(None)
                    }
                    other => other,
                };
                if document && !matches!(verdict, Verdict::Stay(_)) {
                    self.net.document_refused = matches!(verdict, Verdict::Refuse(_));
                    self.net.document_url.clone_from(&url);
                    for on in self.net.moving.iter_mut().filter(|on| on.id == by) {
                        if on.asker == Asker::Itself {
                            on.asker = Asker::Page;
                        }
                    }
                    let asked = self.net.document_requests.entry(by.clone()).or_default();
                    if !posts && !asked.addresses.contains(&url) {
                        asked.addresses.push(url);
                    }
                    self.net.moves += usize::from(moves);
                }
                let session = self.session.clone();
                match verdict {
                    Verdict::Go(host) => {
                        self.net.requests += 1;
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
                        self.net.note(why);
                        self.cdp.send(
                            "Fetch.failRequest",
                            json!({ "requestId": id, "errorReason": "AddressUnreachable" }),
                            &session,
                        )?;
                    }
                    // A navigation that is given up leaves the document in place. For any other
                    // error the engine would show a page of its own. The move that the page has
                    // asked for since goes on.
                    Verdict::Stay(why) => {
                        self.net.moving.retain(|on| on.id != by);
                        if let Some(why) = why {
                            self.net.note(why);
                        }
                        self.cdp.send(
                            "Fetch.failRequest",
                            json!({ "requestId": id, "errorReason": "Aborted" }),
                            &session,
                        )?;
                    }
                }
            }
            "Network.requestWillBeSent" => {
                let id = text(&params["requestId"]);
                self.net.last = Some(now);
                // A redirect sends the same request again: it began when it was first sent.
                let began = *self.net.in_flight.entry(id.clone()).or_insert(now);
                // What a worker does can change the page at any time, so the page is not quiet
                // while the request for its script is open. It is no work of a timer, whoever
                // started the worker: the wait would go on past `settle` for an end that the
                // page is not told of.
                if params["loaderId"].as_str() == Some("") {
                    self.net.apart.insert(id);
                    return Ok(());
                }
                // A document of the top frame. An engine that names no frame here is taken to
                // mean the top one.
                if params["type"].as_str() == Some("Document")
                    && params["frameId"]
                        .as_str()
                        .is_none_or(|f| f == self.net.frame.as_str())
                {
                    let asked = self.net.document_requests.entry(id.clone()).or_default();
                    asked.posts = posts_a_form(&params["request"]);
                    let again = !asked.posts && self.net.shows(&text(&params["request"]["url"]));
                    let known = self.net.moving.iter().any(|on| on.id == id);
                    if self.net.committed.is_some() && !known {
                        // The engine asks the page before it begins a load the driver ordered, and
                        // a script of the page may ask for something in between. The load is the
                        // first that no script began.
                        let ordered = self.net.moving.iter().position(|on| on.id.is_empty());
                        let ordered = ordered
                            .filter(|_| params["initiator"]["type"].as_str() != Some("script"));
                        let asker = if let Some(at) = ordered {
                            self.net.moving.remove(at);
                            Asker::Driver
                        } else if again {
                            Asker::Itself
                        } else {
                            Asker::Page
                        };
                        self.net.moving.push(Move {
                            id: id.clone(),
                            began,
                            asker,
                        });
                    }
                }
                if began == now && self.timers.owed_until.is_some_and(|until| now < until) {
                    self.timers.owed.insert(id);
                }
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
                self.timers.request_answered(&id, now);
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
                let error = params["errorText"].as_str().unwrap_or("");
                if let Some(asked) = self.net.document_requests.get_mut(id) {
                    asked.over = true;
                    // A request that was given up, for the page's next one or by the driver, says
                    // nothing of the document the frame shows.
                    if error != "net::ERR_ABORTED" {
                        self.net.document_error =
                            Some(error).filter(|e| !e.is_empty()).map(str::to_string);
                    }
                }
                self.net.moving.retain(|on| on.id != id);
                self.net.in_flight.remove(id);
                self.timers.request_answered(id, now);
                self.net.last = Some(now);
            }
            "Page.frameNavigated" => {
                let frame = &params["frame"];
                if frame["id"].as_str() == Some(self.net.frame.as_str())
                    && frame.get("parentId").is_none()
                {
                    let loader = text(&frame["loaderId"]);
                    if self.net.committed.as_deref() != Some(loader.as_str()) {
                        // Another document took the frame: the wait starts again for it, and its
                        // timers are its own. A fetch waits for the timers of one document at
                        // most: a page that moves on from a timer would be waited for again on
                        // every document it moves to.
                        if self.net.committed.is_some() {
                            self.net.first_loaded = None;
                            self.net.loaded = None;
                            self.net.dom_ready = false;
                            self.net.nav_started = now;
                            self.timers = Timers {
                                spent: self.timers.spent || self.timers.held,
                                ..Timers::default()
                            };
                        }
                        // What the document that was left still asked for is no work of this
                        // one, and the engine does not tell of its end.
                        self.net.in_flight.clear();
                        // A document it asked for after this one is still on its way.
                        self.net.moving.retain(|on| !on.id.is_empty());
                        let shown = self.net.moving.iter().position(|on| on.id == loader);
                        self.net.moving.drain(..shown.map_or(0, |at| at + 1));
                        for on in &mut self.net.moving {
                            on.asker = Asker::Before;
                        }
                        self.net.again = None;
                        self.net.committed = Some(loader.clone());
                    }
                    let asked = self.net.document_requests.get_mut(&loader);
                    self.net.posted = asked.as_ref().is_some_and(|r| r.posts);
                    if let Some(asked) = asked {
                        self.net.loads.append(&mut asked.addresses);
                    }
                    self.net.address = text(&frame["url"]);
                    // Set when the frame shows the engine's own page for an address it could
                    // not load.
                    self.net.unreachable = frame["unreachableUrl"]
                        .as_str()
                        .filter(|u| !u.is_empty())
                        .map(str::to_string);
                }
            }
            "Page.navigatedWithinDocument"
                if params["frameId"].as_str() == Some(self.net.frame.as_str()) =>
            {
                let url = text(&params["url"]);
                self.net.address = url.split('#').next().unwrap_or("").to_string();
            }
            // A page that writes itself anew, as with `document.open`, fires the event again, and
            // what it wrote starts its work then: the wait starts again. It is still one document.
            // Past the time a page has to go quiet no further event does this, so a page that goes
            // on writing itself anew puts off the end of the wait by no more than that time.
            "Page.loadEventFired" => {
                let first = *self.net.first_loaded.get_or_insert(now);
                if self.net.loaded.is_none() || now.duration_since(first) < self.rewrite {
                    self.net.loaded = Some(now);
                }
            }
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
        self.call_within(session, method, params, CALL_TIMEOUT)
    }

    /// The same, with the time the answer may take.
    fn call_within(
        &mut self,
        session: &str,
        method: &str,
        params: Value,
        limit: Duration,
    ) -> Result<Value, String> {
        let id = self.cdp.send(method, params, session)?;
        let until = self.deadline.min(Instant::now() + limit);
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

    /// The world the page is read in: its document as it is, and nothing of what its scripts have
    /// made of the functions the engine gave them.
    fn world(&mut self, limit: Duration) -> Option<i64> {
        let session = self.session.clone();
        let params = json!({ "frameId": self.net.frame, "worldName": "tided" });
        self.call_within(&session, "Page.createIsolatedWorld", params, limit)
            .ok()
            .and_then(|world| world["executionContextId"].as_i64())
    }

    /// Puts a question of the wait to the page, in the page's own world when none is named, and
    /// gives it so long to answer. A page on its way to another document is asked nothing: the
    /// engine would keep the question, and the next document would answer it.
    fn ask(&mut self, expression: &str, world: Option<i64>, limit: Duration) -> Option<Value> {
        if self.on_its_way().is_some() {
            return None;
        }
        let mut params = json!({ "expression": expression, "returnByValue": true });
        if let Some(id) = world {
            params["contextId"] = json!(id);
        }
        let session = self.session.clone();
        self.call_within(&session, "Runtime.evaluate", params, limit)
            .ok()
    }

    /// Whether an element matches the selector now, or nothing when the page does not say. An
    /// error says that the engine does not take the selector. Each of the two commands this takes
    /// may be answered for as long as `limit`.
    fn selector_is_there(
        &mut self,
        selector: &str,
        limit: Duration,
    ) -> Result<Option<bool>, Failure> {
        // `document.querySelector` is the page's own form where a form has that name, in every
        // world.
        let expression = format!(
            "!!Document.prototype.querySelector.call(document, {})",
            Value::String(selector.to_string())
        );
        let world = self.world(limit);
        let Some(answer) = world.and_then(|world| self.ask(&expression, Some(world), limit)) else {
            return Ok(None);
        };
        if answer.get("exceptionDetails").is_some() {
            return Err(Failure::Selector(format!(
                "wait_selector {:?}: the browser does not take it as a selector",
                shown(selector)
            )));
        }
        Ok(Some(answer["result"]["value"].as_bool() == Some(true)))
    }

    /// Whether the document the frame shows is one a server answered for without refusing: the
    /// only kind that is read.
    fn readable(&self) -> bool {
        self.net
            .committed
            .as_ref()
            .and_then(|id| self.net.responses.get(id))
            .is_some_and(|seen| seen.status < 400)
    }

    /// Asks the page how many of its counted timers are still to run and how many have run.
    /// With `close`, the count is closed from here on to timers that no counted timer's
    /// callback set. A look that is not answered leaves what was known.
    fn look(&mut self, close: bool) {
        self.timers.closed |= close;
        // The count is asked for only where a page will be read. A document that answered 403
        // is that answer, whatever its scripts would do a few seconds on, and the engine's own
        // page for an address that did not load is no page at all.
        if self.timers.spent || !self.readable() {
            return;
        }
        // The engine keeps a look at a page that is about to leave, and the next document runs
        // it. So the count to close is named: that of the document that was looked at before.
        let closes = if self.timers.closed {
            self.timers.document.to_string()
        } else {
            "null".into()
        };
        let expression = TIMERS_LOOK.replace("__CLOSES__", &closes);
        let document = self.net.committed.clone();
        let Some(answer) = self.ask(&expression, None, LOOK_TIMEOUT) else {
            return;
        };
        // Another document has taken the frame meanwhile and answered in place of the one that
        // was asked. Whether it is to be asked at all has still to be decided.
        if self.net.committed != document {
            return;
        }
        let now = Instant::now();
        let count = &answer["result"]["value"];
        let pending = count[0].as_u64().unwrap_or(0) > 0;
        let fired = count[1].as_u64().unwrap_or(0);
        let before = self.timers.looked_at;
        let ran = before.is_some() && fired > self.timers.fired;
        if ran {
            self.timers.done_at = Some(now);
            // What its callback asked for is the timer's work as well: the requests that have
            // begun since the look before and have no answer yet, and those that begin in the
            // quiet period from here.
            let timers = &mut self.timers;
            for (id, began) in &self.net.in_flight {
                let open = !self.net.responses.contains_key(id) && !self.net.apart.contains(id);
                if open && before.is_some_and(|at| *began >= at) {
                    timers.owed.insert(id.clone());
                }
            }
            timers.owed_until = Some(now + QUIET);
        }
        if pending || ran {
            self.timers.seen_at = Some(now);
        }
        self.timers.looked_at = Some(now);
        self.timers.pending = pending;
        self.timers.fired = fired;
        self.timers.document = count[2].clone();
    }

    /// Decides on a page that asked for the address it shows, `url`, while it was held for its
    /// timers only. It would have been read by now, so it is read as it stands unless it has a
    /// reason to be loaded again: the element that is waited for is not in it, it shows nothing,
    /// or it has changed its cookies, by which a page tells the server that it may go on. A page
    /// that does not answer the question has given no reason. Nor is there one once the page has
    /// gone elsewhere, or is on its way there: a load would call it back.
    ///
    /// The driver orders the load itself. The engine gives up what the page asks for until that
    /// begins, and heeds none of its scripts from then on until it is over: a page that asks again
    /// and again would lose each load of its own.
    fn load_again(&mut self, url: &str, found: bool) -> Result<(), String> {
        let document = self.net.committed.clone();
        let reason = !found
            || self
                .ask(RELOAD_REASON, None, LOOK_TIMEOUT)
                .is_some_and(|answer| answer["result"]["value"].as_bool() == Some(true));
        let elsewhere = self.net.moving.iter().any(|on| on.asker != Asker::Itself);
        if !reason || elsewhere || self.net.committed != document {
            self.net.note(format!("{url}: not loaded again"));
            return Ok(());
        }
        self.net.again = None;
        self.net.moving.push(Move {
            id: String::new(),
            began: Instant::now(),
            asker: Asker::Driver,
        });
        let session = self.session.clone();
        self.cdp.send("Page.reload", json!({}), &session)?;
        Ok(())
    }

    /// When the latest of the moves the frame is making began. A page that is held for its timers
    /// and asks for itself makes none: that request is given up.
    fn on_its_way(&self) -> Option<Instant> {
        let mut latest_first = self.net.moving.iter().rev();
        latest_first
            .find(|on| !(self.timers.held && on.will_be_given_up()))
            .map(|on| on.began)
    }

    /// Looks for an element that was not found once more as the wait ends, and gives the page
    /// longer to answer. It may have been too busy to until now, or on its way to an address that
    /// brought nothing. Says whether the wait is over: it is not when the page has meanwhile sent
    /// its frame on, or asked for itself and has to be asked why.
    fn last_look(&mut self, selector: &str, found_in: &mut Option<String>) -> bool {
        let document = self.net.committed.clone();
        if selector.is_empty() || *found_in == document {
            return true;
        }
        let there = self.selector_is_there(selector, CALL_TIMEOUT);
        *found_in = document.clone().filter(|_| matches!(there, Ok(Some(true))));
        let net = &self.net;
        net.committed == document
            && self.on_its_way().is_none()
            && net.again.is_none()
            && net.astray.is_none()
            && net.gone.is_none()
    }

    /// How a wait that ends now went, for a page that loaded at `loaded`.
    fn ended(&self, settled: &'static str, selector: &'static str, loaded: Instant) -> Wait {
        let waited = Instant::now().saturating_duration_since(loaded);
        let (deferred, deferred_for) = match self.timers.seen_at {
            None => ("", Duration::ZERO),
            // The wait ended on work that was still going on.
            Some(_) if self.timers.unfinished() => ("unfinished", waited),
            Some(seen) => ("done", seen.saturating_duration_since(loaded)),
        };
        Wait {
            settled,
            selector,
            waited,
            deferred,
            deferred_for,
        }
    }

    /// Waits for the page to load, then for the selector when one is waited for, for the timers
    /// the page set while it started, and for quiet.
    ///
    /// A page is quiet when nothing is in flight, no network event came for `QUIET`, no counted
    /// timer is still to run and none ran within `QUIET`. The wait ends then, or at `settle`
    /// for a page that does not go quiet. While a counted timer is still to run, or a request
    /// that began as one ran has no answer yet, the wait goes on past `settle`, to `deferred`
    /// at most. Once that work is done, a page that still does not go quiet has `TIMER_GRACE`
    /// more.
    ///
    /// A page whose frame is on its way to another document is not done, and is not asked
    /// anything: the engine keeps a question until the next document is there. The wait goes on
    /// until the address has answered, and starts again for the document that comes.
    fn settle(
        &mut self,
        settle: Duration,
        deferred: Duration,
        selector: &str,
    ) -> Result<Wait, Failure> {
        let deferred = deferred.max(settle);
        // The document the selector was found in: a match in one says nothing of the next.
        let mut found_in: Option<String> = None;
        let mut next_look = Instant::now();
        let named = |found_in: &Option<String>| {
            if selector.is_empty() {
                ""
            } else if found_in.is_some() {
                "found"
            } else {
                "missing"
            }
        };
        loop {
            if let Some(why) = self.net.gone.take() {
                return Err(Failure::Render(why));
            }
            if let Some(url) = self.net.astray.take() {
                return Err(Failure::Astray { url });
            }
            let found =
                selector.is_empty() || (found_in.is_some() && found_in == self.net.committed);
            if let Some(url) = self.net.again.take() {
                self.load_again(&url, found)?;
            }
            let now = Instant::now();
            if now >= self.deadline {
                return Err(Failure::Timeout(
                    "the page took longer than the time this fetch has".into(),
                ));
            }
            // A page can ask for itself without end. Once it has had the time a page has to go
            // quiet, a request of that kind is no move to wait for.
            let moves = &self.net.moving;
            if !moves.is_empty() && moves.iter().all(Move::will_be_given_up) {
                let loaded = self.net.loaded;
                self.timers.held |= loaded.is_some_and(|at| now.duration_since(at) >= settle);
            }
            let moving = self.on_its_way();
            match self.net.loaded {
                _ if moving.is_some_and(|began| now.duration_since(began) >= LOAD_TIMEOUT) => {
                    return Err(Failure::Timeout(format!(
                        "{}: no answer in {} s",
                        self.net.document_url,
                        LOAD_TIMEOUT.as_secs()
                    )));
                }
                _ if moving.is_some() => {}
                Some(at) => {
                    let waited = now.duration_since(at);
                    // A page can ask for itself during every look, and take its time over the
                    // question that follows. It is not looked at past the last limit.
                    if now >= next_look && waited < deferred {
                        if !found {
                            // The selector was tried on the empty page: an error here is no
                            // word on it.
                            let document = self.net.committed.clone();
                            let there = self.selector_is_there(selector, LOOK_TIMEOUT);
                            if matches!(there, Ok(Some(true))) {
                                found_in = document;
                            }
                        }
                        self.look(false);
                        next_look = Instant::now() + PROBE_EVERY;
                        // The look took time, and the frame may have moved on meanwhile.
                        continue;
                    }
                    let quiet = self.net.in_flight.is_empty()
                        && self.net.last.is_none_or(|t| now.duration_since(t) >= QUIET)
                        && waited >= QUIET.min(settle);
                    // The page has gone quiet for the first time, or has had the time a page
                    // has to do so. The timers it set until now are its start; one set later is
                    // counted only when a counted timer's callback set it, so a page that keeps
                    // setting timers is not waited for without end.
                    if !self.timers.closed && (quiet || waited >= settle) {
                        self.look(true);
                        next_look = Instant::now() + PROBE_EVERY;
                        continue;
                    }
                    let ceiling = if self.timers.unfinished() {
                        deferred
                    } else {
                        match self.timers.done_at {
                            Some(done) => settle
                                .max(done.saturating_duration_since(at) + TIMER_GRACE)
                                .min(deferred),
                            None => settle,
                        }
                    };
                    if waited >= ceiling {
                        if !self.last_look(selector, &mut found_in) {
                            continue;
                        }
                        return Ok(self.ended("settle_time", named(&found_in), at));
                    }
                    let ran_lately = self
                        .timers
                        .done_at
                        .is_some_and(|t| now.saturating_duration_since(t) < QUIET);
                    if found && quiet && !self.timers.pending && !ran_lately {
                        return Ok(self.ended("quiet", named(&found_in), at));
                    }
                    self.timers.held |= waited >= settle || (found && quiet);
                }
                None if now.duration_since(self.net.nav_started) >= LOAD_TIMEOUT => {
                    if self.net.dom_ready {
                        // The selector was never looked for in this document: the wait for it
                        // starts at the load event, which did not come.
                        if !self.last_look(selector, &mut found_in) {
                            continue;
                        }
                        return Ok(Wait {
                            settled: "load_timeout",
                            selector: named(&found_in),
                            waited: Duration::ZERO,
                            deferred: "",
                            deferred_for: Duration::ZERO,
                        });
                    }
                    return Err(Failure::Timeout(format!(
                        "the page did not load in {} s",
                        LOAD_TIMEOUT.as_secs()
                    )));
                }
                None => {}
            }
            let step = self.deadline.min(now + Duration::from_millis(50));
            if let Some(message) = self.cdp.next(step)? {
                self.take(message)?;
            }
        }
    }
}

/// The script that counts the page's one-shot timers. It runs in the page's own world before any
/// script of the page, since that is where the page sets its timers, and it is in plain sight
/// there: the count is at `window.tidedTimers`.
const TIMERS: &str = include_str!("timers.js");

/// The count as the page keeps it: timers still to run, timers that have run, and the name of the
/// document. When that is the one named here, the count is closed to timers that no counted
/// timer's callback set.
const TIMERS_LOOK: &str = "(() => { const t = window.tidedTimers; if (!t) return null; if (t.started === __CLOSES__) t.open = false; return [t.pending, t.fired, t.started]; })()";

/// Whether a page has a reason to be loaded again that the page itself can tell: it shows
/// nothing, or its cookies are not what they were before its first script ran.
const RELOAD_REASON: &str = "(() => { const t = window.tidedTimers, b = document.body; return !(b && b.innerText.trim()) || (!!t && document.cookie !== t.cookies); })()";

/// The timer count with its bounds filled in.
fn timers_script() -> String {
    TIMERS
        .replace("__FLOOR__", &TIMER_FLOOR.as_millis().to_string())
        .replace("__CAP__", &TIMER_CAP.as_millis().to_string())
        .replace("__DEPTH__", &TIMER_DEPTH.to_string())
}

/// How much of a selector a failure repeats.
const MAX_SELECTOR_SHOWN: usize = 120;

fn shown(selector: &str) -> String {
    selector.chars().take(MAX_SELECTOR_SHOWN).collect()
}

/// The failure for a selector that was asked for and was not there when the wait ended.
fn missing(selector: &str, wait: &Wait) -> Failure {
    let shown = shown(selector);
    Failure::Timeout(if wait.settled == "load_timeout" {
        format!(
            "nothing matched the selector {shown:?}, and the page had not finished loading after {} s",
            LOAD_TIMEOUT.as_secs()
        )
    } else {
        format!(
            "nothing matched the selector {shown:?} in the {:.1} s waited after the page loaded",
            wait.waited.as_secs_f64()
        )
    })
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
///
/// The page is left open. To close it, or its context, would let go of the requests it still
/// holds, and the site would get them: the caller ends the browser.
pub fn read(
    cdp: &mut Cdp,
    opts: &Options,
    deadline: Instant,
    page: &mut Page,
) -> Result<(), Failure> {
    let net = Net {
        frame: String::new(),
        in_flight: HashMap::new(),
        apart: HashSet::new(),
        finished: HashSet::new(),
        responses: HashMap::new(),
        json: Vec::new(),
        committed: None,
        address: String::new(),
        unreachable: None,
        document_requests: HashMap::new(),
        document_error: None,
        last_document: None,
        document_url: opts.url.clone(),
        document_refused: false,
        posted: false,
        loads: Vec::new(),
        moves: 0,
        astray: None,
        again: None,
        moving: Vec::new(),
        reading: false,
        inner: HashMap::new(),
        nav_started: Instant::now(),
        last: None,
        first_loaded: None,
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
        timers: Timers::default(),
        deadline,
        rewrite: opts.settle,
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
    // The page's one-shot timers are counted from before its first script runs. An engine that
    // does not take the script leaves the wait as it is without the count.
    let _ = run.call(
        "Page.addScriptToEvaluateOnNewDocument",
        json!({ "source": timers_script() }),
    );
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

    // A selector the engine does not take can never match, and the empty page the browser starts
    // on tells: the site is asked for nothing. A browser that does not say has said nothing for it.
    if !opts.wait_selector.is_empty() {
        let said = run.selector_is_there(&opts.wait_selector, CALL_TIMEOUT)?;
        said.ok_or_else(|| "the browser did not answer on its empty page".to_string())?;
    }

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
    let wait = run.settle(opts.settle, opts.deferred, &opts.wait_selector)?;
    run.net.reading = true;
    page.settled = wait.settled;
    page.selector = wait.selector;
    page.waited = wait.waited;
    page.deferred = wait.deferred;
    page.deferred_for = wait.deferred_for;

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
    // A document the browser only shows the source of (JSON, XML, plain text) is read as the
    // text the server sent. One that is no text at all is not read, whatever was waited for.
    let source = if is_html(&page.mime) {
        None
    } else {
        let body = run
            .call("Network.getResponseBody", json!({ "requestId": loader }))
            .map_err(Failure::Render)?;
        if body["base64Encoded"].as_bool() == Some(true) {
            return Err(Failure::NotText {
                mime: page.mime.clone(),
                url: page.final_url.clone(),
            });
        }
        Some(body["body"].as_str().unwrap_or("").to_string())
    };
    // The page answered, and the element the caller waits for is not in it. What is there is
    // not the page that was asked for, and is not handed on as if it were.
    if wait.selector == "missing" {
        return Err(missing(&opts.wait_selector, &wait));
    }

    let script = EXTRACT
        .replace("__MAX__", &opts.max_chars.to_string())
        .replace("__HTML__", if opts.want_html { "true" } else { "false" });
    let world = run.world(CALL_TIMEOUT);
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

    if let Some(text) = source {
        let units: Vec<u16> = text.encode_utf16().collect();
        page.html_bytes = text.len();
        page.title.clear();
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
    /// `react`, which returns the messages the browser would send back. One with an `after` comes
    /// that many milliseconds later. A command that gets none is one the browser leaves
    /// unanswered for as long as the driver waits.
    type React = Box<dyn FnMut(&Value) -> Vec<Value>>;

    pub struct Script {
        queue: VecDeque<(Instant, String)>,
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
                let after = Duration::from_millis(message["after"].as_u64().unwrap_or(0));
                let due = Instant::now() + after;
                self.queue.push_back((due, message.to_string()));
            }
            self.sent.lock().unwrap().push(command);
            Ok(())
        }

        fn recv(&mut self, until: Instant) -> io::Result<Option<String>> {
            let next = (0..self.queue.len()).min_by_key(|i| self.queue[*i].0);
            let due = next.map_or(until, |i| self.queue[i].0.min(until));
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            Ok(next
                .filter(|i| self.queue[*i].0 <= Instant::now())
                .and_then(|i| self.queue.remove(i))
                .map(|(_, message)| message))
        }
    }

    const S: &str = "page-session";

    pub fn event(method: &str, params: Value) -> Value {
        json!({ "method": method, "params": params, "sessionId": S })
    }

    /// A one-shot timer a scripted page set while it loaded, of the kind the driver counts.
    #[derive(Clone)]
    pub struct Timer {
        /// How many milliseconds after the navigation it runs. `u64::MAX` is never.
        pub at: u64,
        /// The events the browser sends when it runs: the requests its callback makes.
        pub events: Vec<Value>,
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
        /// The timers the page set while it loaded.
        pub timers: Vec<Timer>,
        /// Events the browser sends that many milliseconds after the navigation, as when a
        /// request that has been in flight ends.
        pub after: Vec<(u64, Vec<Value>)>,
        /// The text the page shows once all its timers have run and all those events were sent,
        /// when they change it.
        pub text_late: Option<&'static str>,
        /// From how many milliseconds after the navigation a selector that is waited for
        /// matches. `u64::MAX` is never.
        pub selector_at: u64,
    }

    impl Default for Served {
        fn default() -> Served {
            Served {
                status: 200,
                mime: "text/html",
                headers: json!({}),
                extra: vec![],
                text: "# Heading\nBody text.",
                timers: vec![],
                after: vec![],
                text_late: None,
                selector_at: 0,
            }
        }
    }

    fn expression(command: &Value) -> &str {
        command["params"]["expression"].as_str().unwrap_or("")
    }

    /// Whether a command is one of the driver's looks at the page's timer count.
    pub fn is_look(command: &Value) -> bool {
        command["method"] == "Runtime.evaluate" && expression(command).contains("t.fired")
    }

    /// Whether a look closes the count of the document that is called `name`.
    fn closes(look: &str, name: &str) -> bool {
        look.contains(&format!("if (t.started === \"{name}\") t.open = false;"))
    }

    /// Whether a command looks for a selector.
    fn is_probe(command: &Value) -> bool {
        command["method"] == "Runtime.evaluate" && expression(command).contains(".querySelector.")
    }

    /// Whether a command asks the page if it has a reason to be loaded again.
    fn is_question(command: &Value) -> bool {
        command["method"] == "Runtime.evaluate" && expression(command) == RELOAD_REASON
    }

    /// Whether a command asks the page for what it shows: neither a look at the timer count nor
    /// a look for a selector, nor that question.
    pub fn is_reading(command: &Value) -> bool {
        command["method"] == "Runtime.evaluate"
            && !is_look(command)
            && !is_question(command)
            && !is_probe(command)
    }

    /// A browser that serves one document as described.
    pub fn browser(served: Served) -> impl FnMut(&Value) -> Vec<Value> {
        let mut extra = Some(served.extra.clone());
        let mut navigated: Option<Instant> = None;
        let mut ran = vec![false; served.timers.len()];
        let mut sent = vec![false; served.after.len()];
        move |command: &Value| {
            let id = command["id"].as_u64().unwrap();
            let reply = |result: Value| json!({ "id": id, "result": result });
            let since = navigated.map_or(0, |at| at.elapsed().as_millis() as u64);
            match command["method"].as_str().unwrap() {
                "Browser.getVersion" => vec![reply(json!({ "product": "Scripted/1.0" }))],
                "Target.createBrowserContext" => vec![reply(json!({ "browserContextId": "ctx" }))],
                "Target.createTarget" => vec![reply(json!({ "targetId": "target" }))],
                "Target.attachToTarget" => vec![reply(json!({ "sessionId": S }))],
                "Page.getFrameTree" => vec![reply(
                    json!({ "frameTree": { "frame": { "id": "frame", "loaderId": "L0", "url": "about:blank" } } }),
                )],
                "Page.navigate" => {
                    navigated = Some(Instant::now());
                    let url = command["params"]["url"].as_str().unwrap().to_string();
                    let mut out = vec![
                        event(
                            "Fetch.requestPaused",
                            json!({ "requestId": "f-doc", "networkId": "L1", "frameId": "frame", "request": { "url": url }, "resourceType": "Document" }),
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
                "Runtime.evaluate" if is_probe(command) => {
                    assert_eq!(
                        command["params"]["contextId"], 7,
                        "a selector is looked for where the page is read"
                    );
                    vec![reply(
                        json!({ "result": { "type": "boolean", "value": since >= served.selector_at } }),
                    )]
                }
                // A look at the timer count. What a timer that has run since the last look did
                // comes before the answer, as it does from a browser.
                "Runtime.evaluate" if is_look(command) => {
                    let mut out = Vec::new();
                    for ((at, events), sent) in served.after.iter().zip(sent.iter_mut()) {
                        if !*sent && *at <= since {
                            *sent = true;
                            out.extend(events.clone());
                        }
                    }
                    for (timer, ran) in served.timers.iter().zip(ran.iter_mut()) {
                        if !*ran && timer.at <= since {
                            *ran = true;
                            out.extend(timer.events.clone());
                        }
                    }
                    let fired = ran.iter().filter(|ran| **ran).count();
                    out.push(reply(json!({ "result": { "type": "object", "value": [ran.len() - fired, fired, "D1"] } })));
                    out
                }
                "Runtime.evaluate" => {
                    assert_eq!(
                        command["params"]["contextId"], 7,
                        "the page is read in a world of its own"
                    );
                    let wants_html = expression(command).contains("const WANT_HTML = true");
                    let text = match served.text_late {
                        Some(late) if ran.iter().chain(sent.iter()).all(|done| *done) => late,
                        _ => served.text,
                    };
                    let mut value = json!({
                        "url": "http://example.org/final", "title": "A title", "text": text, "truncated": false,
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

    /// A scripted page that sends its frame on.
    struct Moving {
        /// Where the n-th document sends the frame, counted from 1.
        next: fn(usize) -> Option<String>,
        /// How many milliseconds after it loaded it does so: from a timer the driver counts, or
        /// as it loads when this is 0. `AT_CLOSE` is a page whose timer has run and that is
        /// sent on by something else, at the moment the driver closes its count.
        after: fn(usize) -> u64,
        /// Whether the look at that moment comes too late for the page: the engine keeps it, and
        /// the next document answers it.
        keeps: bool,
        /// Whether it does so before it has loaded. The engine then sends no load event for it.
        early: bool,
        /// Whether it has been parsed to its end by then.
        parsed: bool,
        /// Whether the n-th document does so by posting a form.
        posts: fn(usize) -> bool,
        /// How many milliseconds the n-th request for a document takes to be answered.
        takes: fn(usize) -> u64,
        /// Whether the answer to the n-th request is one the engine shows no document for.
        none: fn(usize) -> bool,
        /// The address the n-th document puts in place of its own as it loads, or nothing.
        address: fn(usize) -> &'static str,
        /// Whether the n-th document has the element a selector asks for.
        has_element: fn(usize) -> bool,
        /// Whether the n-th document has a reason to be loaded again.
        has_reason: fn(usize) -> bool,
    }

    const AT_CLOSE: u64 = u64::MAX;

    impl Default for Moving {
        /// A page that stays where it is.
        fn default() -> Moving {
            Moving {
                next: |_| None,
                after: |_| 0,
                keeps: false,
                early: false,
                parsed: false,
                posts: |_| false,
                takes: |_| 0,
                none: |_| false,
                address: |_| "",
                has_element: |_| true,
                has_reason: |_| false,
            }
        }
    }

    /// The n-th request for a document of the top frame, as the browser reports and holds it.
    fn document_request(n: usize, url: &str) -> [Value; 2] {
        [
            event(
                "Network.requestWillBeSent",
                json!({ "requestId": format!("L{n}"), "frameId": "frame", "request": { "url": url }, "type": "Document" }),
            ),
            event(
                "Fetch.requestPaused",
                json!({ "requestId": format!("f-{n}"), "networkId": format!("L{n}"), "frameId": "frame",
                        "request": { "url": url }, "resourceType": "Document" }),
            ),
        ]
    }

    /// The same for a request that a script of the page began.
    fn asked_by_script(n: usize, url: &str) -> [Value; 2] {
        let [mut asked, held] = document_request(n, url);
        asked["params"]["initiator"] = json!({ "type": "script" });
        [asked, held]
    }

    /// What the browser tells as it shows the document that the n-th request brought.
    fn document_shown(n: usize, url: &str) -> Vec<Value> {
        let id = format!("L{n}");
        vec![
            event(
                "Network.responseReceived",
                json!({ "requestId": id, "frameId": "frame", "type": "Document",
                        "response": { "url": url, "status": 200, "mimeType": "text/html", "headers": {} } }),
            ),
            event(
                "Page.frameNavigated",
                json!({ "frame": { "id": "frame", "loaderId": id, "url": url } }),
            ),
            event("Network.loadingFinished", json!({ "requestId": id })),
            event("Page.domContentEventFired", json!({})),
            event("Page.loadEventFired", json!({})),
        ]
    }

    /// The end of a request that brings nothing.
    fn given_up(id: &str) -> Value {
        event(
            "Network.loadingFailed",
            json!({ "requestId": id, "errorText": "net::ERR_ABORTED", "canceled": true }),
        )
    }

    /// A browser that shows a document for each of those requests that the driver lets through,
    /// and keeps the one it has for each that the driver gives up. The text of the n-th document
    /// is "Document n.".
    fn moving(page: Moving) -> impl FnMut(&Value) -> Vec<Value> {
        let mut other = browser(Served::default());
        let mut asked: Vec<String> = Vec::new();
        // How many documents were shown, and which request the last of them came from.
        let mut shown = 0;
        let mut shows = 0;
        let mut navigation = None;
        // When the document that is shown loaded, while its timer is still to run.
        let mut loaded: Option<Instant> = None;
        // When the document the frame is on its way to is there.
        let mut arrives = Instant::now();
        // The look the engine keeps for it, and how often the document that is shown was looked at.
        let mut kept: Option<Value> = None;
        let mut looked = 0;
        move |command: &Value| {
            assert!(
                command["method"] != "Runtime.evaluate" || arrives <= Instant::now(),
                "a page was asked something on its way to another document"
            );
            let id = command["id"].as_u64().unwrap();
            let reply = |result: Value| json!({ "id": id, "result": result });
            let held = command["params"]["requestId"]
                .as_str()
                .and_then(|r| r.strip_prefix("f-"))
                .and_then(|n| n.parse::<usize>().ok());
            // An answer that takes its time, and the document it brings, come late. So does the
            // request of a load the driver orders: longer after the order than a page is quiet.
            let after = match command["method"].as_str() {
                Some("Fetch.continueRequest") => held.map_or(0, page.takes),
                Some("Page.reload") => 700,
                _ => 0,
            };
            arrives = arrives.max(Instant::now() + Duration::from_millis(after));
            let mut goes_to = None;
            let mut out = match (command["method"].as_str().unwrap(), held) {
                ("Page.navigate", _) => {
                    navigation = Some(id);
                    goes_to = command["params"]["url"].as_str().map(str::to_string);
                    vec![]
                }
                ("Page.reload", _) => {
                    goes_to = asked.get(shows - 1).cloned();
                    vec![reply(json!({}))]
                }
                ("Fetch.continueRequest", Some(n)) if (page.none)(n) => {
                    vec![reply(json!({})), given_up(&format!("L{n}"))]
                }
                ("Fetch.continueRequest", Some(n)) => {
                    let url = &asked[n - 1];
                    shown += 1;
                    shows = n;
                    if (page.after)(shown) == 0 {
                        goes_to = (page.next)(shown);
                    } else {
                        loaded = (page.next)(shown).map(|_| arrives);
                    }
                    let mut out = vec![
                        reply(json!({})),
                        event(
                            "Network.responseReceived",
                            json!({ "requestId": format!("L{n}"), "frameId": "frame", "type": "Document",
                                    "response": { "url": url, "status": 200, "mimeType": "text/html", "headers": {} } }),
                        ),
                        event(
                            "Page.frameNavigated",
                            json!({ "frame": { "id": "frame", "loaderId": format!("L{n}"), "url": url } }),
                        ),
                    ];
                    out.extend(navigation.take().map(|id: u64| {
                        json!({ "id": id, "result": { "frameId": "frame", "loaderId": "L1" } })
                    }));
                    looked = 0;
                    out.extend(kept.take().map(|id| {
                        json!({ "id": id, "result": { "result": { "type": "object", "value": [u8::from(loaded.is_some()), 0, format!("D{shown}")] } } })
                    }));
                    out.push(event(
                        "Network.loadingFinished",
                        json!({ "requestId": format!("L{n}") }),
                    ));
                    // A frame inside the page has an address of its own.
                    for (frame, url) in [
                        ("frame", (page.address)(shown)),
                        ("inner", "about:srcdoc#x"),
                    ] {
                        if !url.is_empty() {
                            out.push(event(
                                "Page.navigatedWithinDocument",
                                json!({ "frameId": frame, "url": url }),
                            ));
                        }
                    }
                    let whole = goes_to.is_none() || !page.early;
                    if whole || page.parsed {
                        out.push(event("Page.domContentEventFired", json!({})));
                    }
                    if whole {
                        out.push(event("Page.loadEventFired", json!({})));
                    }
                    out
                }
                ("Fetch.failRequest", Some(n)) => {
                    vec![reply(json!({})), given_up(&format!("L{n}"))]
                }
                ("Runtime.evaluate", _) if is_look(command) => {
                    let after = (page.after)(shown);
                    looked += 1;
                    let count = match loaded {
                        Some(_) if after == AT_CLOSE => {
                            if closes(expression(command), &format!("D{shown}")) {
                                goes_to = (page.next)(shown);
                            }
                            [0, u8::from(looked > 1)]
                        }
                        Some(at) if at.elapsed() >= Duration::from_millis(after) => {
                            goes_to = (page.next)(shown);
                            [0, 1]
                        }
                        Some(_) => [1, 0],
                        None => [0, 0],
                    };
                    let [pending, fired] = count;
                    let answer = reply(
                        json!({ "result": { "type": "object", "value": [pending, fired, format!("D{shown}")] } }),
                    );
                    if goes_to.is_some() {
                        loaded = None;
                        kept = page.keeps.then(|| json!(id));
                    }
                    if kept.is_some() {
                        vec![]
                    } else {
                        vec![answer]
                    }
                }
                ("Runtime.evaluate", _) if is_reading(command) => {
                    let value = json!({ "title": "", "text": format!("Document {shown}."), "truncated": false,
                                        "links": [], "html_bytes": 11 });
                    vec![reply(
                        json!({ "result": { "type": "string", "value": value.to_string() } }),
                    )]
                }
                ("Runtime.evaluate", _) => {
                    let says = if is_question(command) {
                        page.has_reason
                    } else {
                        page.has_element
                    };
                    vec![reply(
                        json!({ "result": { "type": "boolean", "value": says(shown) } }),
                    )]
                }
                _ => other(command),
            };
            if let Some(url) = goes_to {
                asked.push(url);
                let mut events = document_request(asked.len(), &asked[asked.len() - 1]);
                if shown > 0 && (page.posts)(shown) {
                    for event in &mut events {
                        event["params"]["request"]["method"] = json!("POST");
                    }
                }
                out.extend(events);
                // The engine gives up what the page was still loading.
                out.push(given_up("S1"));
            }
            for message in &mut out {
                message["after"] = json!(after);
            }
            out
        }
    }

    /// The requests for a document that the driver let through, and those it gave up.
    fn documents(sent: &[Value]) -> (usize, usize) {
        let held = |method: &str| {
            sent_with(sent, method)
                .iter()
                .filter(|c| {
                    let id = c["params"]["requestId"].as_str().unwrap_or("");
                    id.starts_with("f-") && c["params"]["errorReason"] != "BlockedByClient"
                })
                .count()
        };
        (held("Fetch.continueRequest"), held("Fetch.failRequest"))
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
            deferred: Duration::from_millis(1800),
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

    /// The commands that asked the page for what it shows.
    fn readings(sent: &[Value]) -> Vec<&Value> {
        sent.iter().filter(|c| is_reading(c)).collect()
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
    fn a_frame_inside_the_page_is_held_to_the_numbers_of_the_page() {
        let asks = |id: &str, frame: &str, path: &str, method: &str| {
            let request = json!({ "url": format!("http://example.org/{path}"), "method": method });
            event(
                "Fetch.requestPaused",
                json!({ "requestId": id, "frameId": frame, "request": request, "resourceType": "Document" }),
            )
        };
        let mut hop = asks("f-hop", "a", "ad", "GET");
        hop["params"]["redirectedRequestId"] = "f-post".into();
        let mut extra = vec![
            asks("f-a1", "a", "ad", "GET"),
            asks("f-a2", "a", "ad", "GET"),
            asks("f-a3", "a", "ad", "GET"),
            // A form that is posted there and a redirect to it are no loads of the address.
            asks("f-post", "a", "ad", "POST"),
            hop,
            // Another frame has a count of its own.
            asks("f-b1", "b", "ad", "GET"),
            // What a form was posted to can still be loaded.
            asks("f-d1", "d", "ad", "POST"),
            asks("f-d2", "d", "ad", "POST"),
            asks("f-d3", "d", "ad", "GET"),
        ];
        extra.extend(
            (1..=MAX_MOVES + 2).map(|n| asks(&format!("f-c{n}"), "c", &n.to_string(), "GET")),
        );
        let (script, sent) = Script::new(browser(Served {
            extra,
            ..Served::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
        assert_eq!(page.text, "# Heading\nBody text.");
        assert_eq!(
            page.refused,
            [
                "http://example.org/ad: not followed in a frame of the page",
                "http://example.org/7: not followed in a frame of the page"
            ]
        );
        let sent = sent.lock().unwrap();
        let given_up: Vec<(&str, &str)> = sent_with(&sent, "Fetch.failRequest")
            .iter()
            .map(|c| {
                let of = |key: &str| c["params"][key].as_str().unwrap();
                (of("requestId"), of("errorReason"))
            })
            .collect();
        assert_eq!(given_up, [("f-a3", "Aborted"), ("f-c7", "Aborted")]);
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
            paused("f-again", "http://10.0.0.7/admin", "Fetch"),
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
        // A reason is named once, however often it comes up.
        // Only the hosts of requests that were let through are approved for the proxy: no host
        // of a skipped or refused request, and no host of a socket, which is not a request the
        // reader holds.
        APPROVED.with(|a| assert_eq!(*a.borrow(), ["example.org", "api.example.org"]));
        assert_eq!(
            (page.requests, page.skipped, page.refused.len()),
            (3, 1, 3),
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
                ("f-again", "AddressUnreachable"),
                ("f-meta", "AddressUnreachable"),
                ("f-file", "AddressUnreachable")
            ]
        );
        assert_eq!(
            sent_with(&sent, "Page.handleJavaScriptDialog")[0]["params"]["accept"],
            false
        );
        // The page ran in a context made for it, and neither was closed: that would let go of
        // the requests that are still held.
        assert_eq!(
            sent_with(&sent, "Target.createTarget")[0]["params"]["browserContextId"],
            "ctx"
        );
        for close in ["Target.closeTarget", "Target.disposeBrowserContext"] {
            assert!(sent_with(&sent, close).is_empty(), "{close}");
        }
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
    fn a_page_that_refused_is_not_waited_for_whatever_timers_it_set() {
        // The page answers 403 and has a timer still to run, as a page does that would send its
        // frame on a few seconds later.
        let served = Served {
            status: 403,
            timers: vec![Timer {
                at: u64::MAX,
                events: vec![],
            }],
            ..Served::default()
        };
        let (script, sent) = Script::new(browser(served));
        let mut cdp = Cdp::new(Box::new(script));
        let mut page = Page::default();
        let got = super::read(
            &mut cdp,
            &options("http://example.org/gate"),
            deadline(),
            &mut page,
        );
        assert!(
            matches!(got, Err(Failure::Status { status: 403, .. })),
            "{got:?}"
        );
        // The wait ended as it does for a page with no timer, and the count was never asked for.
        assert_eq!(page.deferred, "");
        assert!(
            page.waited < Duration::from_millis(1500),
            "{:?}",
            page.waited
        );
        assert!(looks(&sent.lock().unwrap()).is_empty());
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

    #[test]
    fn a_document_that_is_no_text_is_that_and_not_a_missing_selector() {
        let served = |mime| Served {
            mime,
            selector_at: u64::MAX,
            ..Served::default()
        };
        let mut opts = options("http://example.org/paper");
        opts.wait_selector = "#never".into();
        // Another try would bring the same document, so it is not answered as a timeout.
        let (script, _) = Script::new(browser(served("application/pdf")));
        let mut cdp = Cdp::new(Box::new(script));
        assert!(matches!(
            read(&mut cdp, &opts, deadline()),
            Err(Failure::NotText { .. })
        ));
        // Where the document is text, the selector was what made it the page to read.
        let (script, _) = Script::new(browser(served("application/json")));
        let mut cdp = Cdp::new(Box::new(script));
        assert!(matches!(
            read(&mut cdp, &opts, deadline()),
            Err(Failure::Timeout(_))
        ));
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

    /// A browser that serves a page whose events up to the load event come at other times: `at`
    /// says how many milliseconds after the navigation, for the event it is given.
    fn loading(
        served: Served,
        at: impl Fn(&str) -> Option<u64> + 'static,
    ) -> impl FnMut(&Value) -> Vec<Value> {
        let mut inner = browser(served);
        move |command: &Value| {
            let mut out = inner(command);
            if command["method"] == "Page.navigate" {
                out.retain_mut(|message| {
                    let after = at(message["method"].as_str().unwrap_or(""));
                    message["after"] = json!(after.unwrap_or(0));
                    after.is_some()
                });
            }
            out
        }
    }

    #[test]
    fn a_page_has_a_quiet_period_after_it_has_loaded() {
        // The load event comes 800 ms after the last request ended. What the page does then has
        // yet to show in its network.
        let (script, _) = Script::new(loading(Served::default(), |event| {
            Some(if event == "Page.loadEventFired" {
                800
            } else {
                0
            })
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
        assert_eq!(page.settled, "quiet");
        assert!(
            page.waited >= Duration::from_millis(500) && page.waited < Duration::from_millis(600),
            "{:?}",
            page.waited
        );
    }

    #[test]
    fn a_page_that_does_not_finish_loading_is_read_when_it_has_been_parsed() {
        let without_load = |event: &str| (event != "Page.loadEventFired").then_some(0);
        let mut opts = options("http://example.org/start");
        let (script, _) = Script::new(loading(Served::default(), without_load));
        let mut cdp = Cdp::new(Box::new(script));
        let started = Instant::now();
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!(
            (page.settled, page.selector, page.text.as_str()),
            ("load_timeout", "", "# Heading\nBody text.")
        );
        assert!(
            started.elapsed() >= LOAD_TIMEOUT && started.elapsed() < LOAD_TIMEOUT * 2,
            "{:?}",
            started.elapsed()
        );

        // A selector is looked for then, and not before: the wait for it starts at the load.
        opts.wait_selector = "#ready".into();
        for (selector_at, found) in [(0, true), (u64::MAX, false)] {
            let served = Served {
                selector_at,
                ..Served::default()
            };
            let (script, _) = Script::new(loading(served, without_load));
            let mut cdp = Cdp::new(Box::new(script));
            match read(&mut cdp, &opts, deadline()) {
                Ok(page) => assert_eq!((page.selector, found), ("found", true)),
                Err(Failure::Timeout(text)) => {
                    assert!(
                        !found && text.contains("not finished loading after 2 s"),
                        "{text}"
                    )
                }
                other => panic!("{other:?}"),
            }
        }

        // One that was not parsed to its end is no page.
        opts.wait_selector.clear();
        let (script, _) = Script::new(loading(Served::default(), |event| {
            (!matches!(event, "Page.loadEventFired" | "Page.domContentEventFired")).then_some(0)
        }));
        let mut cdp = Cdp::new(Box::new(script));
        match read(&mut cdp, &opts, deadline()) {
            Err(Failure::Timeout(text)) => assert_eq!(text, "the page did not load in 2 s"),
            other => panic!("{other:?}"),
        }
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
        assert_eq!((page.settled, page.deferred), ("settle_time", ""));
        assert!(
            started.elapsed() >= Duration::from_millis(600)
                && started.elapsed() < Duration::from_secs(5)
        );
        // The longer limit is for a timer that is still to run. This page has none.
        assert!(
            page.waited >= Duration::from_millis(600) && page.waited < Duration::from_millis(1200),
            "{:?}",
            page.waited
        );
    }

    #[test]
    fn a_page_that_goes_on_writing_itself_anew_has_the_time_of_a_page_twice() {
        // The page writes itself anew every 250 ms, and each time the engine reports a load
        // event and some requests. The third load comes within the 600 ms this run has for a page
        // to go quiet, and the fourth does not.
        let again = |n: u64| {
            let mut events = json_request(&format!("X{n}"), "http://example.org/api");
            events.push(event("Page.loadEventFired", json!({})));
            (n * 250, events)
        };
        let (script, _) = Script::new(browser(Served {
            after: (1..20).map(again).collect(),
            ..Served::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let started = Instant::now();
        let page = read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
        assert_eq!(page.settled, "settle_time");
        assert!(
            page.waited >= Duration::from_millis(600) && page.waited < Duration::from_millis(800),
            "{:?}",
            page.waited
        );
        assert!(
            started.elapsed() >= Duration::from_millis(1050)
                && started.elapsed() < Duration::from_millis(1400),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_page_that_writes_the_page_proper_over_itself_is_waited_for_from_then_on() {
        // A shell fetches the page proper for 450 ms and writes it over itself. That one asks for
        // its body as it starts, and has it when the time that began with the shell is over.
        let (script, _) = Script::new(browser(Served {
            after: vec![
                (
                    450,
                    vec![
                        event("Page.loadEventFired", json!({})),
                        event(
                            "Network.requestWillBeSent",
                            json!({ "requestId": "X1", "request": { "url": "http://example.org/body" }, "type": "Fetch" }),
                        ),
                    ],
                ),
                (
                    800,
                    vec![
                        event(
                            "Network.responseReceived",
                            json!({ "requestId": "X1", "type": "Fetch", "response": { "url": "http://example.org/body", "status": 200, "mimeType": "text/plain" } }),
                        ),
                        event("Network.loadingFinished", json!({ "requestId": "X1" })),
                    ],
                ),
            ],
            text_late: Some("The page proper, with its body."),
            ..Served::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
        assert_eq!(page.text, "The page proper, with its body.");

        // The next document of the frame has its own first load event.
        let mut inner = moving(Moving {
            next: |n| (n == 1).then(|| "http://example.org/next".into()),
            takes: |n| if n == 2 { 700 } else { 0 },
            ..Moving::default()
        });
        let mut arrived: Option<Instant> = None;
        let mut again = false;
        let (script, _) = Script::new(move |command: &Value| {
            let mut out = inner(command);
            if command["params"]["requestId"] == "f-2" {
                arrived = Some(Instant::now() + Duration::from_millis(700));
            }
            let due = arrived.is_some_and(|at| at.elapsed() >= Duration::from_millis(300));
            if is_look(command) && due && !again {
                again = true;
                out.insert(0, event("Page.loadEventFired", json!({})));
            }
            out
        });
        let mut cdp = Cdp::new(Box::new(script));
        let started = Instant::now();
        let page = read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
        assert_eq!(page.text, "Document 2.");
        assert!(
            started.elapsed() >= Duration::from_millis(700 + 300 + 500),
            "{:?}",
            started.elapsed()
        );
    }

    /// The driver's looks at the timer count, as the expressions it sent.
    fn looks(sent: &[Value]) -> Vec<&str> {
        sent.iter().filter(|c| is_look(c)).map(expression).collect()
    }

    #[test]
    fn the_timer_count_is_put_in_the_page_before_the_page_is_asked_for() {
        let (script, sent) = Script::new(browser(Served::default()));
        let mut cdp = Cdp::new(Box::new(script));
        read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
        let sent = sent.lock().unwrap();
        let at = |method: &str| sent.iter().position(|c| c["method"] == method);
        let put = at("Page.addScriptToEvaluateOnNewDocument").expect("no timer count was put in");
        assert!(put < at("Page.navigate").unwrap());
        assert_eq!(sent[put]["sessionId"], S);
        // It runs in the page's own world, where the page sets its timers, with its bounds
        // filled in.
        assert!(sent[put]["params"].get("worldName").is_none());
        let source = sent[put]["params"]["source"].as_str().unwrap();
        for part in [
            "const FLOOR = 500;",
            "const CAP = 5000;",
            "const DEPTH = 2;",
            "window.tidedTimers = state;",
        ] {
            assert!(source.contains(part), "{part} is not in the script");
        }
        assert!(!source.contains("__"), "a bound was left out");
    }

    #[test]
    fn a_body_that_a_timer_brings_is_waited_for_past_the_time_a_page_has_to_go_quiet() {
        // The page sets a timer as it loads. 900 ms later the timer asks for the body.
        let served = Served {
            timers: vec![Timer {
                at: 900,
                events: json_request("X2", "http://example.org/api/body"),
            }],
            text_late: Some("# Heading\nBody text.\nLate body."),
            ..Served::default()
        };
        let (script, sent) = Script::new(browser(served));
        let mut cdp = Cdp::new(Box::new(script));
        let mut opts = options("http://example.org/start");
        opts.deferred = Duration::from_secs(5);
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!(
            (page.settled, page.deferred, page.text.as_str()),
            ("quiet", "done", "# Heading\nBody text.\nLate body.")
        );
        // Past the 600 ms this page has to go quiet, by a quiet period after the timer ran.
        assert!(
            page.waited >= Duration::from_millis(1350) && page.waited < Duration::from_secs(3),
            "{:?}",
            page.waited
        );
        assert!(
            page.deferred_for >= Duration::from_millis(850) && page.deferred_for < page.waited,
            "{:?}",
            page.deferred_for
        );
        // The count was closed to new timers once the page had first gone quiet, and not before.
        // It was closed by the name the document had given itself: the engine can hand a look on
        // to the next document, and the count of that one must stay open.
        let sent = sent.lock().unwrap();
        let looks = looks(&sent);
        let closing = looks.iter().position(|l| closes(l, "D1"));
        assert!(
            closing.is_some_and(|at| {
                at >= 1
                    && looks[..at].iter().all(|l| l.contains("=== null) t.open"))
                    && looks[at..].iter().all(|l| closes(l, "D1"))
            }),
            "{looks:?}"
        );
    }

    #[test]
    fn what_a_timer_started_has_a_quiet_period_of_its_own() {
        // The timer runs 300 ms after the page loaded and the network says nothing of it: its
        // callback changed the page, or is about to ask for something.
        let served = Served {
            timers: vec![Timer {
                at: 300,
                events: vec![],
            }],
            ..Served::default()
        };
        let (script, _) = Script::new(browser(served));
        let mut cdp = Cdp::new(Box::new(script));
        let mut opts = options("http://example.org/start");
        opts.deferred = Duration::from_secs(5);
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!((page.settled, page.deferred), ("quiet", "done"));
        // Not at the 500 ms a page with no timer is read at: a quiet period after the timer.
        assert!(
            page.waited >= Duration::from_millis(780) && page.waited < Duration::from_secs(3),
            "{:?}",
            page.waited
        );
    }

    #[test]
    fn the_count_is_closed_when_the_page_goes_quiet_or_has_had_its_time() {
        // A timer that never runs keeps the wait open, so that there are looks to the end of it.
        let busy = vec![event(
            "Network.requestWillBeSent",
            json!({ "requestId": "poll", "request": { "url": "http://example.org/poll" }, "type": "Fetch" }),
        )];
        for (settle, extra) in [
            // The page is quiet long before its 1.5 s are over.
            (1500, vec![]),
            // The page is never quiet, and has had its time after 500 ms.
            (500, busy),
        ] {
            let (script, sent) = Script::new(browser(Served {
                extra,
                timers: vec![Timer {
                    at: u64::MAX,
                    events: vec![],
                }],
                ..Served::default()
            }));
            let mut cdp = Cdp::new(Box::new(script));
            let mut opts = options("http://example.org/start");
            opts.settle = Duration::from_millis(settle);
            read(&mut cdp, &opts, deadline()).unwrap();
            // A look every 100 ms or so: the first few leave the count open, those after 500 ms
            // do not, and there are more than ten of these.
            let sent = sent.lock().unwrap();
            let looks = looks(&sent);
            let open = looks.iter().take_while(|l| !closes(l, "D1")).count();
            assert!((3..=6).contains(&open), "{open} of {}", looks.len());
            assert!(looks.len() - open >= 7, "{open} of {}", looks.len());
        }
    }

    #[test]
    fn a_timer_that_ran_between_two_looks_is_part_of_the_trace() {
        // The page was too busy to answer a look while its timer was still to run.
        let mut inner = browser(Served::default());
        let mut looked = 0;
        let (script, _) = Script::new(move |command: &Value| {
            if !is_look(command) {
                return inner(command);
            }
            looked += 1;
            vec![
                json!({ "id": command["id"], "result": { "result": { "type": "object", "value": [0, u8::from(looked > 2), "D1"] } } }),
            ]
        });
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
        assert_eq!((page.settled, page.deferred), ("quiet", "done"));
        assert!(page.deferred_for >= Duration::from_millis(150));
    }

    #[test]
    fn a_timer_that_ran_before_the_page_had_loaded_is_not_waited_for() {
        // The first look finds one timer that has run already and none still to run: what the
        // page did while it loaded is behind it, as it is for a page with no timer.
        let served = Served {
            timers: vec![Timer {
                at: 0,
                events: vec![],
            }],
            ..Served::default()
        };
        let (script, _) = Script::new(browser(served));
        let mut cdp = Cdp::new(Box::new(script));
        let mut opts = options("http://example.org/start");
        opts.deferred = Duration::from_secs(5);
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!((page.settled, page.deferred), ("quiet", ""));
        assert!(
            page.waited < Duration::from_millis(900),
            "{:?}",
            page.waited
        );
    }

    #[test]
    fn a_timer_that_is_still_to_run_holds_the_wait_to_its_own_limit() {
        let served = Served {
            timers: vec![Timer {
                at: u64::MAX,
                events: vec![],
            }],
            ..Served::default()
        };
        let (script, _) = Script::new(browser(served.clone()));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
        assert_eq!((page.settled, page.deferred), ("settle_time", "unfinished"));
        assert!(
            page.waited >= Duration::from_millis(1800) && page.waited < Duration::from_millis(3300),
            "{:?}",
            page.waited
        );
        assert!(
            page.deferred_for >= Duration::from_millis(1500),
            "{:?}",
            page.deferred_for
        );

        // A wait the caller named is the one limit, with a timer still to run or without.
        let (script, _) = Script::new(browser(served));
        let mut cdp = Cdp::new(Box::new(script));
        let mut opts = options("http://example.org/start");
        opts.deferred = opts.settle;
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!((page.settled, page.deferred), ("settle_time", "unfinished"));
        assert!(
            page.waited >= Duration::from_millis(600) && page.waited < Duration::from_millis(1200),
            "{:?}",
            page.waited
        );
    }

    /// A request the page makes from a timer, and its answer, which a test sends later.
    fn asked_from_a_timer(id: &str) -> (Vec<Value>, Vec<Value>) {
        let mut events = json_request(id, "http://example.org/api/body");
        let answer = events.split_off(1);
        (events, answer)
    }

    #[test]
    fn a_request_that_began_as_a_timer_ran_is_waited_for_until_it_is_answered() {
        // The timer runs 300 ms after the page loaded and asks for the body, at once or 200 ms
        // later, as a callback does that waits for something first. The body takes until 2.8 s to
        // come: longer than the grace that follows a timer.
        for at_once in [true, false] {
            let (asked, answer) = asked_from_a_timer("X2");
            let (with_it, later) = if at_once {
                (asked, vec![])
            } else {
                (vec![], asked)
            };
            let served = Served {
                timers: vec![Timer {
                    at: 300,
                    events: with_it,
                }],
                after: vec![(500, later), (2800, answer)],
                text_late: Some("# Heading\nBody text.\nLate body."),
                ..Served::default()
            };
            let (script, _) = Script::new(browser(served));
            let mut cdp = Cdp::new(Box::new(script));
            let mut opts = options("http://example.org/start");
            opts.deferred = Duration::from_secs(8);
            let page = read(&mut cdp, &opts, deadline()).unwrap();
            assert_eq!(
                (page.settled, page.deferred, page.text.as_str()),
                ("quiet", "done", "# Heading\nBody text.\nLate body.")
            );
            assert!(
                page.waited >= Duration::from_millis(3250) && page.waited < Duration::from_secs(6),
                "{:?}",
                page.waited
            );
            // The work was last seen when the answer came.
            assert!(
                page.deferred_for >= Duration::from_millis(2750) && page.deferred_for < page.waited,
                "{:?}",
                page.deferred_for
            );
        }
    }

    #[test]
    fn a_request_that_began_as_a_timer_ran_and_is_not_answered_holds_the_wait_to_its_own_limit() {
        let (asked, _) = asked_from_a_timer("X2");
        let served = Served {
            timers: vec![Timer {
                at: 300,
                events: asked,
            }],
            ..Served::default()
        };
        let (script, _) = Script::new(browser(served));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
        assert_eq!((page.settled, page.deferred), ("settle_time", "unfinished"));
        // The 1.8 s this run has for work a timer put off, and not the 600 ms a page has to go
        // quiet. The work was still going on when the wait ended.
        assert!(
            page.waited >= Duration::from_millis(1800) && page.waited < Duration::from_millis(3300),
            "{:?}",
            page.waited
        );
        assert_eq!(page.deferred_for, page.waited);
    }

    /// The request for a worker's script. The engine names no document that made it, and tells of
    /// nothing further.
    fn worker_script(id: &str) -> Vec<Value> {
        let mut asked = asked_from_a_timer(id).0;
        asked[0]["params"]["loaderId"] = json!("");
        asked
    }

    #[test]
    fn what_a_worker_brings_is_waited_for_like_any_other_late_text() {
        // The page starts a worker as it loads. A second later the page shows what the worker
        // found, and no event of the network has told of that.
        let served = |extra| Served {
            extra,
            after: vec![(1000, vec![])],
            text_late: Some("Found by the worker."),
            ..Served::default()
        };
        let mut opts = options("http://example.org/start");
        opts.settle = Duration::from_millis(1500);
        let (script, _) = Script::new(browser(served(worker_script("W1"))));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!(
            (page.text.as_str(), page.settled, page.deferred),
            ("Found by the worker.", "settle_time", "")
        );

        // A request of that kind whose end the engine does tell of is over then.
        let mut asked = worker_script("W1");
        asked.push(event(
            "Network.loadingFinished",
            json!({ "requestId": "W1" }),
        ));
        let (script, _) = Script::new(browser(served(asked)));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!(
            (page.text.as_str(), page.settled),
            ("# Heading\nBody text.", "quiet")
        );
    }

    #[test]
    fn the_script_of_a_worker_is_no_work_of_a_timer() {
        // A timer starts a worker, and another a moment later. The page has the grace that
        // follows a timer, and is not held for an end that it is not told of.
        let (script, _) = Script::new(browser(Served {
            timers: vec![Timer {
                at: 700,
                events: worker_script("W1"),
            }],
            after: vec![(850, worker_script("W2"))],
            ..Served::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let mut opts = options("http://example.org/start");
        opts.deferred = Duration::from_secs(8);
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!((page.settled, page.deferred), ("settle_time", "done"));
        assert!(
            page.waited >= Duration::from_millis(700) + TIMER_GRACE
                && page.waited < Duration::from_secs(4),
            "{:?}",
            page.waited
        );
    }

    #[test]
    fn a_request_that_was_answered_and_does_not_end_has_the_grace_and_no_more() {
        // The timer's request is answered at once and never ends, as the engine reports a
        // request whose body the page does not read.
        let (mut asked, mut answer) = asked_from_a_timer("X2");
        answer.truncate(1);
        asked.extend(answer);
        let served = Served {
            timers: vec![Timer {
                at: 300,
                events: asked,
            }],
            ..Served::default()
        };
        let (script, _) = Script::new(browser(served));
        let mut cdp = Cdp::new(Box::new(script));
        let mut opts = options("http://example.org/start");
        opts.deferred = Duration::from_secs(10);
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!((page.settled, page.deferred), ("settle_time", "done"));
        assert!(
            page.waited >= TIMER_GRACE && page.waited < TIMER_GRACE + Duration::from_millis(1500),
            "{:?}",
            page.waited
        );
    }

    #[test]
    fn a_page_that_does_not_go_quiet_has_a_grace_after_its_timer_ran_and_no_more() {
        // A request that stays open from before the timer, which is therefore not the timer's
        // work, and a timer that runs 200 ms after the page loaded. The request is redirected as
        // the timer runs and once more after it: it is still the same request.
        let poll = event(
            "Network.requestWillBeSent",
            json!({ "requestId": "poll", "request": { "url": "http://example.org/poll" }, "type": "Fetch" }),
        );
        let served = Served {
            extra: vec![poll.clone()],
            timers: vec![Timer {
                at: 200,
                events: vec![poll.clone()],
            }],
            after: vec![(400, vec![poll])],
            ..Served::default()
        };
        let (script, _) = Script::new(browser(served.clone()));
        let mut cdp = Cdp::new(Box::new(script));
        let mut opts = options("http://example.org/live");
        opts.deferred = Duration::from_secs(10);
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!((page.settled, page.deferred), ("settle_time", "done"));
        // Past its 600 ms by the 2 s that follow the timer, and far short of the 10 s.
        assert!(
            page.waited >= Duration::from_millis(2200) && page.waited < Duration::from_millis(3200),
            "{:?}",
            page.waited
        );

        // The time after a timer ends with the limit for all of a page's timers.
        let (script, _) = Script::new(browser(served));
        let mut cdp = Cdp::new(Box::new(script));
        opts.deferred = Duration::from_millis(1200);
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert!(
            page.waited >= Duration::from_millis(1200) && page.waited < Duration::from_millis(1700),
            "{:?}",
            page.waited
        );
    }

    #[test]
    fn the_timers_of_one_document_are_waited_for_in_a_fetch() {
        // Every document sends the frame on from a timer. The first is waited for; the second is
        // read when it is quiet, before its timer runs. A look at the first that the second
        // answers changes nothing about that.
        let mut opts = options("http://example.org/start");
        opts.deferred = Duration::from_secs(8);
        for keeps in [false, true] {
            let (script, sent) = Script::new(moving(Moving {
                next: |n| Some(format!("http://example.org/{n}")),
                after: |_| 700,
                keeps,
                ..Moving::default()
            }));
            let mut cdp = Cdp::new(Box::new(script));
            let page = read(&mut cdp, &opts, deadline()).unwrap();
            assert_eq!(
                (page.text.as_str(), page.settled, page.deferred),
                ("Document 2.", "quiet", "")
            );
            assert_eq!(documents(&sent.lock().unwrap()), (2, 0));
        }

        // That holds for every document after the first that was waited for. The second sends
        // the frame on as it loads, and the timer of the third is not waited for.
        let (script, sent) = Script::new(moving(Moving {
            next: |n| Some(format!("http://example.org/{n}")),
            after: |n| if n == 2 { 0 } else { 700 },
            ..Moving::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!(page.text, "Document 3.");
        assert_eq!(documents(&sent.lock().unwrap()), (3, 0));

        // A document that does not hold the wait leaves it to the next: the first sends the
        // frame on as it loads, and the second from a timer, to a third.
        let (script, sent) = Script::new(moving(Moving {
            next: |n| (n < 3).then(|| format!("http://example.org/{n}")),
            after: |n| if n == 1 { 0 } else { 700 },
            ..Moving::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!(page.text, "Document 3.");
        assert_eq!(documents(&sent.lock().unwrap()), (3, 0));

        // Nor does one whose timers ran while its network was still busy. It would have been
        // read no sooner without them.
        let (script, sent) = Script::new(moving(Moving {
            next: |n| (n < 3).then(|| format!("http://example.org/{n}")),
            after: |n| if n == 1 { AT_CLOSE } else { 700 },
            keeps: true,
            ..Moving::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!(page.text, "Document 3.");
        assert_eq!(documents(&sent.lock().unwrap()), (3, 0));
    }

    #[test]
    fn a_page_that_does_not_answer_a_look_is_read_as_it_would_be_without_the_count() {
        let mut inner = browser(Served::default());
        let (script, _) = Script::new(move |command: &Value| {
            // The page's scripts keep it busy: no look at its timers is answered.
            if is_look(command) {
                return vec![];
            }
            inner(command)
        });
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options("http://example.org/busy"), deadline()).unwrap();
        assert_eq!(
            (page.deferred, page.text.as_str()),
            ("", "# Heading\nBody text.")
        );
        // Two looks were given up after a second each: the first, and the one that closes the
        // count. The time the page has to go quiet was over by then.
        assert!(
            page.waited >= Duration::from_millis(1900) && page.waited < Duration::from_secs(3),
            "{:?}",
            page.waited
        );
    }

    /// Whether a command is one that a page has to answer itself.
    fn asks_the_page(command: &Value) -> bool {
        command["method"] == "Runtime.evaluate" || command["method"] == "Page.createIsolatedWorld"
    }

    #[test]
    fn a_page_too_busy_to_say_whether_the_element_is_there_is_asked_again_as_the_wait_ends() {
        // The scripts of the page keep it busy for a while from its load on. What it is asked
        // meanwhile it answers when they are done. By then three questions of the wait were given
        // up after a second each, and the last one has waited for more than that. The last page
        // here gets busy between the two commands that a look for the element takes.
        for (busy, found, asked) in [
            (4500, true, asks_the_page as fn(&Value) -> bool),
            (60_000, false, asks_the_page),
            (60_000, false, |command| {
                command["method"] == "Runtime.evaluate"
            }),
        ] {
            let mut inner = browser(Served::default());
            let mut until: Option<Instant> = None;
            let (script, _) = Script::new(move |command: &Value| {
                let mut out = inner(command);
                if command["method"] == "Page.navigate" {
                    until = Some(Instant::now() + Duration::from_millis(busy));
                }
                if let (Some(until), true) = (until, asked(command)) {
                    let left = until.saturating_duration_since(Instant::now());
                    for message in &mut out {
                        message["after"] = json!(left.as_millis() as u64);
                    }
                }
                out
            });
            let mut cdp = Cdp::new(Box::new(script));
            let mut opts = options("http://example.org/busy");
            opts.wait_selector = "#ready".into();
            let mut page = Page::default();
            let started = Instant::now();
            let got = super::read(&mut cdp, &opts, deadline(), &mut page);
            assert_eq!(page.settled, "settle_time");
            if found {
                got.unwrap();
                assert_eq!(page.selector, "found");
                assert!(page.waited < Duration::from_secs(5), "{:?}", page.waited);
            } else {
                // A page that does not answer in the time one command has is not waited for.
                assert!(matches!(got, Err(Failure::Timeout(_))), "{got:?}");
                assert_eq!(page.selector, "missing");
                assert!(
                    started.elapsed() < Duration::from_secs(4) + CALL_TIMEOUT,
                    "{:?}",
                    started.elapsed()
                );
            }
        }
    }

    #[test]
    fn a_page_that_was_on_its_way_to_no_document_is_asked_for_the_element_after_it() {
        // As it loads, the page goes to an address that brings no document, and the answer to
        // that comes when the time to go quiet is over. It was asked nothing until then.
        let away = |then: fn(usize) -> bool| Moving {
            next: |n| (n == 1).then(|| "http://example.org/file".into()),
            takes: |n| if n == 2 { 1000 } else { 0 },
            none: |n| n == 2,
            has_element: then,
            ..Moving::default()
        };
        let mut opts = options("http://example.org/start");
        opts.wait_selector = "#ready".into();
        let (script, _) = Script::new(moving(away(|_| true)));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!(
            (page.text.as_str(), page.selector, page.settled),
            ("Document 1.", "found", "settle_time")
        );
        let (script, _) = Script::new(moving(away(|_| false)));
        let mut cdp = Cdp::new(Box::new(script));
        assert!(matches!(
            read(&mut cdp, &opts, deadline()),
            Err(Failure::Timeout(_))
        ));
    }

    /// A browser that does something else than answer when the element is looked for a last time:
    /// `then` has the command, and the browser that has served the page until now.
    fn at_the_last_look<B: FnMut(&Value) -> Vec<Value>>(
        mut inner: B,
        mut then: impl FnMut(&Value, &mut B) -> Vec<Value>,
    ) -> impl FnMut(&Value) -> Vec<Value> {
        let mut loaded: Option<Instant> = None;
        let mut over = false;
        move |command: &Value| {
            // A scripted page would make its move at a look at its timers.
            if is_look(command) && !over {
                return vec![
                    json!({ "id": command["id"], "result": { "result": { "value": [0, 0, "D1"] } } }),
                ];
            }
            if command["method"] == "Page.navigate" {
                loaded = Some(Instant::now());
            }
            // The wait has one limit, and what is asked after it is the last look.
            let late = loaded.is_some_and(|at| at.elapsed() >= Duration::from_millis(600));
            if is_probe(command) && late && !over {
                over = true;
                return then(command, &mut inner);
            }
            inner(command)
        }
    }

    #[test]
    fn a_page_that_moves_on_as_it_is_asked_a_last_time_is_read_where_it_arrives() {
        // The element is not in the first document. As it is looked for a last time, the page
        // sends its frame on to the document that has it. The answer may come before that is
        // there, or after.
        for after in [0, 100] {
            let inner = moving(Moving {
                next: |n| (n == 1).then(|| "http://example.org/next".into()),
                after: |_| AT_CLOSE,
                has_element: |n| n == 2,
                ..Moving::default()
            });
            let (script, sent) = Script::new(at_the_last_look(inner, move |command, inner| {
                let mut look = command.clone();
                look["params"]["expression"] = json!(TIMERS_LOOK.replace("__CLOSES__", "\"D1\""));
                let mut out = inner(&look);
                out.retain(|message| message["id"].is_null());
                out.push(
                    json!({ "id": command["id"], "after": after, "result": { "result": { "value": false } } }),
                );
                out
            }));
            let mut cdp = Cdp::new(Box::new(script));
            let mut opts = options("http://example.org/start");
            opts.wait_selector = "#ready".into();
            opts.deferred = opts.settle;
            let page = read(&mut cdp, &opts, deadline()).unwrap();
            assert_eq!(
                (page.text.as_str(), page.selector, page.settled),
                ("Document 2.", "found", "quiet")
            );
            assert_eq!(documents(&sent.lock().unwrap()), (2, 0));
        }
    }

    #[test]
    fn what_ends_the_page_as_it_is_asked_a_last_time_is_the_answer() {
        // The element is there by then. That says nothing of a page that has crashed, nor of one
        // that wants to go further than it is followed.
        let ended = |last: fn(usize) -> Vec<Value>| {
            let inner = moving(Moving {
                next: |n| (n <= MAX_MOVES).then(|| format!("http://example.org/{n}")),
                has_element: |_| false,
                ..Moving::default()
            });
            let (script, _) = Script::new(at_the_last_look(inner, move |command, _| {
                let mut out = last(MAX_MOVES + 2);
                out.push(json!({ "id": command["id"], "result": { "result": { "value": true } } }));
                out
            }));
            let mut cdp = Cdp::new(Box::new(script));
            let mut opts = options("http://example.org/start");
            opts.wait_selector = "#ready".into();
            opts.deferred = opts.settle;
            read(&mut cdp, &opts, deadline())
        };
        match ended(|_| vec![event("Inspector.targetCrashed", json!({}))]) {
            Err(Failure::Render(text)) => assert_eq!(text, "the page crashed"),
            other => panic!("{other:?}"),
        }
        match ended(|n| document_request(n, "http://example.org/further").to_vec()) {
            Err(Failure::Astray { url }) => assert_eq!(url, "http://example.org/further"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_page_that_asks_for_itself_as_it_is_asked_a_last_time_is_loaded_again_for_a_reason() {
        // A timer still to run holds the page past the time it has to go quiet, and the element is
        // not in it. As it is looked for a last time, the page asks for itself. The engine may
        // have given that up before the answer is there, or not yet.
        for (there, reason, after) in [
            (true, false, 0),
            (true, false, 50),
            (true, true, 50),
            (false, false, 0),
            (false, false, 50),
        ] {
            let mut inner = moving(Moving {
                next: |n| (n == 1).then(|| "http://example.org/start".into()),
                after: |n| if n == 1 { 60_000 } else { 0 },
                has_element: |n| n == 2,
                has_reason: if reason { |_| true } else { |_| false },
                ..Moving::default()
            });
            let mut loaded: Option<Instant> = None;
            let mut left = false;
            let (script, sent) = Script::new(move |command: &Value| {
                if command["method"] == "Page.navigate" {
                    loaded = Some(Instant::now());
                }
                let over = loaded.is_some_and(|at| at.elapsed() >= Duration::from_millis(1800));
                if is_probe(command) && over && !left {
                    left = true;
                    let mut out = document_request(8, "http://example.org/start").to_vec();
                    out.push(
                        json!({ "id": command["id"], "after": after, "result": { "result": { "value": there } } }),
                    );
                    return out;
                }
                inner(command)
            });
            let mut cdp = Cdp::new(Box::new(script));
            let mut opts = options("http://example.org/start");
            opts.wait_selector = "#ready".into();
            let page = read(&mut cdp, &opts, deadline()).unwrap();
            assert_eq!(page.selector, "found");
            let sent = sent.lock().unwrap();
            let reloads = sent_with(&sent, "Page.reload").len();
            if there && !reason {
                // It has the element now, so it is read as it stands, and the trace says so.
                assert_eq!((page.text.as_str(), reloads), ("Document 1.", 0));
                assert_eq!(page.refused, ["http://example.org/start: not loaded again"]);
            } else {
                // Without the element, or with another reason, it is loaded once more.
                assert_eq!((page.text.as_str(), reloads), ("Document 2.", 1));
                assert!(page.refused.is_empty(), "{:?}", page.refused);
            }
        }
    }

    #[test]
    fn a_page_that_asks_for_itself_at_every_look_does_not_put_off_the_last_one() {
        // It was loaded twice, and the element is in neither. From then on it asks for itself
        // each time the element is looked for, which is given up each time.
        let mut inner = moving(Moving {
            next: |n| (n == 1).then(|| "http://example.org/start".into()),
            has_element: |_| false,
            ..Moving::default()
        });
        let mut asked = 2;
        let mut there = false;
        let (script, sent) = Script::new(move |command: &Value| {
            let mut out = inner(command);
            there |= command["params"]["requestId"] == "f-2";
            if there && is_probe(command) {
                asked += 1;
                out.splice(0..0, document_request(asked, "http://example.org/start"));
            }
            out
        });
        let mut cdp = Cdp::new(Box::new(script));
        let mut opts = options("http://example.org/start");
        opts.wait_selector = "#ready".into();
        let started = Instant::now();
        match read(&mut cdp, &opts, deadline()) {
            Err(Failure::Timeout(text)) => assert!(text.starts_with("nothing matched"), "{text}"),
            other => panic!("{other:?}"),
        }
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        assert!(documents(&sent.lock().unwrap()).1 > 2);
    }

    #[test]
    fn an_element_that_was_found_is_not_looked_for_again() {
        // The page has the element for a moment, and does not go quiet after that.
        let mut inner = browser(Served {
            extra: vec![event(
                "Network.requestWillBeSent",
                json!({ "requestId": "X9", "request": { "url": "http://example.org/stream" }, "type": "Fetch" }),
            )],
            ..Served::default()
        });
        let mut loaded = false;
        let mut found = false;
        let (script, _) = Script::new(move |command: &Value| {
            loaded |= command["method"] == "Page.navigate";
            if is_probe(command) && loaded {
                let there = !std::mem::replace(&mut found, true);
                return vec![
                    json!({ "id": command["id"], "result": { "result": { "value": there } } }),
                ];
            }
            inner(command)
        });
        let mut cdp = Cdp::new(Box::new(script));
        let mut opts = options("http://example.org/start");
        opts.wait_selector = "#ready".into();
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!((page.selector, page.settled), ("found", "settle_time"));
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
            "!!Document.prototype.querySelector.call(document, \"main > article[data-id=\\\"7\\\"]\")"
        );
    }

    #[test]
    fn a_selector_that_appears_late_is_found() {
        // The element is there 300 ms after the page loaded.
        let (script, _) = Script::new(browser(Served {
            selector_at: 300,
            ..Served::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let mut opts = options("http://example.org/app");
        opts.wait_selector = "#late".into();
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!((page.selector, page.settled), ("found", "quiet"));
        assert!(
            page.waited >= Duration::from_millis(300),
            "{:?}",
            page.waited
        );

        // An element that a timer of the page brings is found past the time a page has to go
        // quiet: the wait for it lasts as long as the wait for the timer.
        let (script, _) = Script::new(browser(Served {
            selector_at: 950,
            timers: vec![Timer {
                at: 900,
                events: vec![],
            }],
            ..Served::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        opts.deferred = Duration::from_secs(5);
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!(
            (page.selector, page.settled, page.deferred),
            ("found", "quiet", "done")
        );
        assert!(
            page.waited >= Duration::from_millis(900),
            "{:?}",
            page.waited
        );
    }

    #[test]
    fn a_selector_that_never_appears_is_a_timeout_and_no_page() {
        let (script, sent) = Script::new(browser(Served {
            selector_at: u64::MAX,
            ..Served::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let mut opts = options("http://example.org/app");
        opts.wait_selector = "#never".into();
        let mut page = Page::default();
        match super::read(&mut cdp, &opts, deadline(), &mut page) {
            Err(Failure::Timeout(text)) => {
                assert!(
                    text.starts_with("nothing matched the selector \"#never\" in the ")
                        && text.ends_with(" s waited after the page loaded"),
                    "{text}"
                )
            }
            other => panic!("{other:?}"),
        }
        // What the run saw is kept for the trace, and nothing was read from the page.
        assert_eq!(
            (
                page.product.as_str(),
                page.settled,
                page.selector,
                page.requests
            ),
            ("Scripted/1.0", "settle_time", "missing", 1)
        );
        assert!(
            page.waited >= Duration::from_millis(600) && page.waited < Duration::from_millis(1200),
            "{:?}",
            page.waited
        );
        assert!(page.text.is_empty() && readings(&sent.lock().unwrap()).is_empty());

        // A long selector is not repeated whole.
        let (script, _) = Script::new(browser(Served {
            selector_at: u64::MAX,
            ..Served::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        opts.wait_selector = "a".repeat(4000);
        match read(&mut cdp, &opts, deadline()) {
            Err(Failure::Timeout(text)) => assert!(text.len() < 300, "{}", text.len()),
            other => panic!("{other:?}"),
        }

        // A refusal by the page is still its status.
        let (script, _) = Script::new(browser(Served {
            status: 404,
            selector_at: u64::MAX,
            ..Served::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        opts.wait_selector = "#never".into();
        assert!(matches!(
            read(&mut cdp, &opts, deadline()),
            Err(Failure::Status { status: 404, .. })
        ));
    }

    /// What the browser answers when an expression throws.
    fn thrown(command: &Value) -> Value {
        json!({ "id": command["id"], "result": {
            "result": { "type": "object", "subtype": "error" },
            "exceptionDetails": { "text": "Uncaught Error" } } })
    }

    #[test]
    fn a_selector_the_engine_does_not_take_is_the_callers_to_put_right() {
        let mut inner = browser(Served::default());
        let (script, sent) = Script::new(move |command: &Value| {
            if is_probe(command) {
                return vec![thrown(command)];
            }
            inner(command)
        });
        let mut cdp = Cdp::new(Box::new(script));
        let mut opts = options("http://example.org/app");
        opts.wait_selector = "p[".into();
        let started = Instant::now();
        match read(&mut cdp, &opts, deadline()) {
            Err(Failure::Selector(text)) => assert!(text.contains("\"p[\""), "{text}"),
            other => panic!("{other:?}"),
        }
        // It is said before the site is asked for anything, and without the wait.
        assert!(started.elapsed() < Duration::from_millis(500));
        assert!(sent_with(&sent.lock().unwrap(), "Page.navigate").is_empty());

        // A browser that is slow to say so has the time any command has, and one that does not
        // answer at all has not taken the selector.
        for after in [Some(1200), None] {
            let mut inner = browser(Served::default());
            let (script, sent) = Script::new(move |command: &Value| {
                if !is_probe(command) {
                    return inner(command);
                }
                let mut answer = thrown(command);
                answer["after"] = json!(after);
                after.map(|_| answer).into_iter().collect()
            });
            let mut cdp = Cdp::new(Box::new(script));
            match read(&mut cdp, &opts, deadline()) {
                Err(Failure::Selector(_)) if after.is_some() => {}
                Err(Failure::Browser(text)) if after.is_none() => {
                    assert!(text.contains("did not answer"), "{text}")
                }
                other => panic!("{after:?}: {other:?}"),
            }
            assert!(sent_with(&sent.lock().unwrap(), "Page.navigate").is_empty());
        }

        // Once the page is there, an error is no word on the selector: it was taken before.
        let mut inner = browser(Served::default());
        let mut navigated = false;
        let (script, _) = Script::new(move |command: &Value| {
            navigated |= command["method"] == "Page.navigate";
            if navigated && is_probe(command) {
                return vec![thrown(command)];
            }
            inner(command)
        });
        let mut cdp = Cdp::new(Box::new(script));
        opts.wait_selector = "#ready".into();
        match read(&mut cdp, &opts, deadline()) {
            Err(Failure::Timeout(text)) => assert!(text.contains("\"#ready\""), "{text}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_selector_found_in_one_document_is_looked_for_again_in_the_next() {
        let (script, _) = Script::new(moving(Moving {
            next: |n| (n == 1).then(|| "http://example.org/next".into()),
            after: |_| 700,
            has_element: |n| n == 1,
            ..Moving::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let mut opts = options("http://example.org/start");
        opts.wait_selector = "#ready".into();
        let mut page = Page::default();
        match super::read(&mut cdp, &opts, deadline(), &mut page) {
            Err(Failure::Timeout(text)) => {
                assert!(text.contains("nothing matched the selector"), "{text}")
            }
            other => panic!("the first document's element was taken for the second's: {other:?}"),
        }
        assert_eq!(page.selector, "missing");

        // The other way round: the element is on the page the frame ends on.
        let (script, _) = Script::new(moving(Moving {
            next: |n| (n == 1).then(|| "http://example.org/next".into()),
            has_element: |n| n == 2,
            ..Moving::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!(
            (page.selector, page.text.as_str()),
            ("found", "Document 2.")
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
            readings(&sent.lock().unwrap()).is_empty(),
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

        // A document the page made up, with no load behind it at all. A request that was given
        // up before it is no load that failed.
        let made_up = vec![
            event(
                "Network.requestWillBeSent",
                json!({ "requestId": "L3", "frameId": "frame", "request": { "url": "http://example.org/gone" }, "type": "Document" }),
            ),
            event(
                "Network.loadingFailed",
                json!({ "requestId": "L3", "errorText": "net::ERR_ABORTED", "canceled": true }),
            ),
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
    fn a_page_on_its_way_to_another_document_is_waited_for() {
        // The next address takes longer to answer than a page has to go quiet, and longer than
        // the wait for a timer. The page is asked nothing until the answer is there: the engine
        // would keep the question, and here it is a failure of the test.
        for selector in ["", "#ready"] {
            let (script, sent) = Script::new(moving(Moving {
                next: |n| (n == 1).then(|| "http://example.org/next".into()),
                takes: |n| if n == 2 { 1900 } else { 0 },
                has_element: |n| n == 2,
                ..Moving::default()
            }));
            let mut cdp = Cdp::new(Box::new(script));
            let mut opts = options("http://example.org/start");
            opts.wait_selector = selector.into();
            let page = read(&mut cdp, &opts, deadline()).unwrap();
            assert_eq!(
                (page.text.as_str(), page.settled),
                ("Document 2.", "quiet"),
                "{selector:?}"
            );
            assert!(page.waited < Duration::from_secs(1), "{:?}", page.waited);
            assert_eq!(documents(&sent.lock().unwrap()), (2, 0));
        }

        // What the page was still asking for as it was left is not waited for: the engine tells
        // of no end to it.
        let mut inner = moving(Moving {
            next: |n| (n == 1).then(|| "http://example.org/next".into()),
            ..Moving::default()
        });
        let (script, _) = Script::new(move |command: &Value| {
            let mut out = inner(command);
            if command["params"]["requestId"] == "f-1" {
                out.push(event(
                    "Network.requestWillBeSent",
                    json!({ "requestId": "icon", "loaderId": "L1", "request": { "url": "http://example.org/icon" }, "type": "Other" }),
                ));
            }
            out
        });
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
        assert_eq!((page.text.as_str(), page.settled), ("Document 2.", "quiet"));

        // That the page before it had loaded, and had been parsed, says nothing of the next one.
        let mut inner = moving(Moving {
            next: |n| (n == 1).then(|| "http://example.org/next".into()),
            ..Moving::default()
        });
        let (script, _) = Script::new(move |command: &Value| {
            let mut out = inner(command);
            if command["params"]["requestId"] == "f-2" {
                out.retain(|message| {
                    message["method"] != "Page.domContentEventFired"
                        && message["method"] != "Page.loadEventFired"
                });
            }
            out
        });
        let mut cdp = Cdp::new(Box::new(script));
        match read(&mut cdp, &options("http://example.org/start"), deadline()) {
            Err(Failure::Timeout(text)) => assert_eq!(text, "the page did not load in 2 s"),
            other => panic!("{other:?}"),
        }

        // An address that brings no document leaves the frame where it is, and that is read.
        let (script, _) = Script::new(moving(Moving {
            next: |n| (n == 1).then(|| "http://example.org/file".into()),
            takes: |n| if n == 2 { 1000 } else { 0 },
            none: |n| n == 2,
            ..Moving::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
        assert_eq!(
            (page.text.as_str(), page.final_url.as_str()),
            ("Document 1.", "http://example.org/start")
        );

        // An address that does not answer in the time an address has is a timeout.
        let (script, _) = Script::new(moving(Moving {
            next: |n| (n == 1).then(|| "http://example.org/slow".into()),
            takes: |n| if n == 2 { 60_000 } else { 0 },
            ..Moving::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let started = Instant::now();
        match read(&mut cdp, &options("http://example.org/start"), deadline()) {
            Err(Failure::Timeout(text)) => {
                assert_eq!(text, "http://example.org/slow: no answer in 2 s")
            }
            other => panic!("{other:?}"),
        }
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn the_documents_of_frames_in_the_page_are_no_moves_of_it() {
        // The page adds frames after it has loaded, more than a page may move, and each shows the
        // page's own address. The last of them does not answer.
        let frames = (2..=9).flat_map(|n| {
            let mut asked = document_request(n, "http://example.org/start").to_vec();
            for event in &mut asked {
                event["params"]["frameId"] = json!(format!("inner-{n}"));
            }
            asked.extend((n < 9).then(|| {
                event(
                    "Network.loadingFinished",
                    json!({ "requestId": format!("L{n}") }),
                )
            }));
            asked
        });
        let (script, sent) = Script::new(browser(Served {
            after: vec![(100, frames.collect())],
            ..Served::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
        // It is waited for like any other request: until the page's time is up.
        assert_eq!(
            (page.text.as_str(), page.settled),
            ("# Heading\nBody text.", "settle_time")
        );
        assert!(page.waited < Duration::from_secs(1), "{:?}", page.waited);
        assert!(page.refused.is_empty(), "{:?}", page.refused);
        let sent = sent.lock().unwrap();
        let let_through = sent_with(&sent, "Fetch.continueRequest");
        for n in 2..=9 {
            let id = format!("f-{n}");
            assert!(
                let_through.iter().any(|c| c["params"]["requestId"] == id),
                "{id}"
            );
        }
    }

    #[test]
    fn a_page_that_goes_on_loading_itself_again_is_read_as_it_stands() {
        let (script, sent) = Script::new(moving(Moving {
            next: |_| Some("http://example.org/start".into()),
            ..Moving::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
        assert_eq!(
            (page.text.as_str(), page.settled, page.final_url.as_str()),
            ("Document 2.", "quiet", "http://example.org/start")
        );
        assert_eq!(page.refused, ["http://example.org/start: not loaded again"]);
        let sent = sent.lock().unwrap();
        assert_eq!(documents(&sent), (MAX_LOADS, 1));
        // Given up, and for this reason: any other shows a page of the engine's own.
        assert_eq!(
            sent_with(&sent, "Fetch.failRequest")[0]["params"]["errorReason"],
            "Aborted"
        );
    }

    #[test]
    fn a_page_that_goes_on_loading_itself_again_before_it_has_loaded_is_a_failure() {
        let (script, sent) = Script::new(moving(Moving {
            next: |_| Some("http://example.org/start".into()),
            early: true,
            ..Moving::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let started = Instant::now();
        match read(&mut cdp, &options("http://example.org/start"), deadline()) {
            Err(Failure::Astray { url }) => assert_eq!(url, "http://example.org/start"),
            other => panic!("a part of a page was read as the page: {other:?}"),
        }
        // It is said at once, and not when a load event that does not come is given up.
        assert!(started.elapsed() < Duration::from_secs(2));
        let sent = sent.lock().unwrap();
        assert_eq!(documents(&sent), (MAX_LOADS, 1));
        assert!(readings(&sent).is_empty());

        // One that asks as it has been parsed is all there, and is read as it stands.
        let (script, sent) = Script::new(moving(Moving {
            next: |_| Some("http://example.org/start".into()),
            early: true,
            parsed: true,
            ..Moving::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
        assert_eq!((page.text.as_str(), page.settled), ("Document 2.", "quiet"));
        assert_eq!(page.refused, ["http://example.org/start: not loaded again"]);
        assert_eq!(documents(&sent.lock().unwrap()), (MAX_LOADS, 1));

        // The second load may be the one that gets through.
        let (script, _) = Script::new(moving(Moving {
            next: |n| (n < 2).then(|| "http://example.org/start".into()),
            early: true,
            ..Moving::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
        assert_eq!(page.text, "Document 2.");
    }

    #[test]
    fn a_page_held_for_its_timers_is_loaded_again_only_for_a_reason() {
        // The page goes quiet, and 700 ms after it loaded a timer loads it again. That is well
        // inside the time it has to go quiet: being quiet is what it would have been read for.
        let again = || Moving {
            next: |_| Some("http://example.org/start".into()),
            after: |_| 700,
            ..Moving::default()
        };
        let mut opts = options("http://example.org/start");
        opts.settle = Duration::from_millis(1500);
        opts.deferred = Duration::from_secs(8);

        // It is read as it stands, and is not waited for any longer than its timer.
        let (script, sent) = Script::new(moving(again()));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!(
            (page.text.as_str(), page.settled, page.deferred),
            ("Document 1.", "quiet", "done")
        );
        assert_eq!(page.refused, ["http://example.org/start: not loaded again"]);
        assert!(page.waited < Duration::from_secs(4), "{:?}", page.waited);
        let commands = sent.lock().unwrap();
        assert_eq!(documents(&commands), (1, 1));
        assert!(sent_with(&commands, "Page.reload").is_empty());
        // The page's own request is given up before the page is asked: the engine keeps a
        // question to a page that is on its way elsewhere until it has arrived.
        let given_up = commands
            .iter()
            .position(|c| c["method"] == "Fetch.failRequest");
        let asked = commands.iter().position(is_question);
        assert!(
            given_up.is_some() && given_up < asked,
            "{given_up:?} {asked:?}"
        );
        drop(commands);

        // With a reason it is loaded once more, by the driver, and the document that comes is
        // read when it is quiet.
        let (script, sent) = Script::new(moving(Moving {
            has_reason: |_| true,
            ..again()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!(page.text, "Document 2.");
        assert!(page.refused.is_empty(), "{:?}", page.refused);
        let commands = sent.lock().unwrap();
        assert_eq!(documents(&commands), (2, 1));
        assert_eq!(sent_with(&commands, "Page.reload").len(), 1);
        drop(commands);

        // An element that is waited for and is not there is a reason, and the page is not asked
        // for another. Without that element the page is not quiet, so here the timer comes after
        // the time it has.
        opts.settle = Duration::from_millis(600);
        let (script, sent) = Script::new(moving(Moving {
            has_element: |n| n == 2,
            ..again()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        opts.wait_selector = "#results".into();
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!(
            (page.text.as_str(), page.selector),
            ("Document 2.", "found")
        );
        let commands = sent.lock().unwrap();
        assert_eq!(documents(&commands), (2, 1));
        assert_eq!(sent_with(&commands, "Page.reload").len(), 1);
        assert!(!commands.iter().any(is_question));
    }

    #[test]
    fn a_page_is_at_the_address_its_scripts_gave_it() {
        // The page put another address in place of its own, and a timer loads it again there.
        let (script, sent) = Script::new(moving(Moving {
            next: |_| Some("http://example.org/start?view=1".into()),
            after: |_| 700,
            address: |_| "http://example.org/start?view=1#latest",
            ..Moving::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let mut opts = options("http://example.org/start");
        opts.deferred = Duration::from_secs(8);
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!(
            (page.text.as_str(), page.final_url.as_str()),
            ("Document 1.", "http://example.org/start")
        );
        assert_eq!(documents(&sent.lock().unwrap()), (1, 1));

        // One that asks for the address it came from goes to another page than the one it is at.
        // The driver follows it there, and orders no load of its own: that would bring the page
        // at the address it shows.
        let (script, sent) = Script::new(moving(Moving {
            next: |n| (n == 1).then(|| "http://example.org/start".into()),
            after: |_| 700,
            address: |n| {
                if n == 1 {
                    "http://example.org/step/2"
                } else {
                    ""
                }
            },
            has_reason: |_| true,
            ..Moving::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!(page.text, "Document 2.");
        let commands = sent.lock().unwrap();
        assert_eq!(documents(&commands), (2, 0));
        assert!(sent_with(&commands, "Page.reload").is_empty());
    }

    #[test]
    fn a_page_that_keeps_asking_for_itself_does_not_outlast_the_wait() {
        // A timer still to run holds the page. From then on it asks for itself while it is looked
        // at, and is slow to say that it has no reason to.
        let mut inner = browser(Served {
            timers: vec![Timer {
                at: u64::MAX,
                events: vec![],
            }],
            ..Served::default()
        });
        let mut asked = 0;
        let (script, sent) = Script::new(move |command: &Value| {
            let id = &command["id"];
            if is_question(command) {
                // It asks for itself during that as well.
                asked += 1;
                let mut out = document_request(asked, "http://example.org/start").to_vec();
                out.push(json!({ "id": id, "after": 200, "result": { "result": { "type": "boolean", "value": false } } }));
                return out;
            }
            let mut out = inner(command);
            if is_look(command) && closes(expression(command), "D1") {
                asked += 1;
                if asked > 1 {
                    out.splice(0..0, document_request(asked, "http://example.org/start"));
                }
            }
            if command["method"] == "Fetch.failRequest" {
                out.push(given_up(&format!("L{asked}")));
            }
            out
        });
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
        assert_eq!((page.settled, page.deferred), ("settle_time", "unfinished"));
        // The 1.8 s this run has for a page with a timer still to run.
        assert!(
            page.waited >= Duration::from_millis(1800) && page.waited < Duration::from_millis(2400),
            "{:?}",
            page.waited
        );
        assert!(documents(&sent.lock().unwrap()).1 > 3);
    }

    #[test]
    fn a_request_for_itself_that_will_be_given_up_does_not_hold_the_wait() {
        // A timer still to run holds the page, and it asks for itself over and over. The engine
        // gives each request up for the next before it has held it, so that one is always open and
        // none ever comes to be decided on.
        for (selector, selector_at) in [("", 0), ("#never", u64::MAX)] {
            let mut inner = browser(Served {
                timers: vec![Timer {
                    at: u64::MAX,
                    events: vec![],
                }],
                selector_at,
                ..Served::default()
            });
            let mut asked = 1;
            let (script, sent) = Script::new(move |command: &Value| {
                let mut out = inner(command);
                if is_look(command) && closes(expression(command), "D1") {
                    if asked > 1 {
                        out.push(given_up(&format!("L{asked}")));
                    }
                    asked += 1;
                    out.push(asked_by_script(asked, "http://example.org/start")[0].clone());
                }
                out
            });
            let mut cdp = Cdp::new(Box::new(script));
            let mut opts = options("http://example.org/start");
            opts.wait_selector = selector.into();
            let began = Instant::now();
            match read(&mut cdp, &opts, deadline()) {
                Ok(page) => assert_eq!((selector, page.settled), ("", "settle_time")),
                Err(Failure::Timeout(why)) => assert!(why.contains("#never"), "{why}"),
                Err(other) => panic!("{other:?}"),
            }
            // The 1.8 s this run has for a page with a timer still to run.
            let took = began.elapsed();
            assert!(
                took >= Duration::from_millis(1800) && took < Duration::from_millis(2600),
                "{took:?}"
            );
            assert_eq!(documents(&sent.lock().unwrap()), (1, 0));
        }
    }

    #[test]
    fn a_form_that_is_posted_to_the_pages_own_address_is_no_load_of_it() {
        let mut opts = options("http://example.org/start");
        opts.deferred = Duration::from_secs(8);

        // The page is held for a timer, and the timer posts a form. What comes back is read.
        let (script, sent) = Script::new(moving(Moving {
            next: |_| Some("http://example.org/start".into()),
            after: |_| 700,
            posts: |_| true,
            ..Moving::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!(page.text, "Document 2.");
        assert!(page.refused.is_empty(), "{:?}", page.refused);
        assert_eq!(documents(&sent.lock().unwrap()), (2, 0));

        // The answer to a form goes back to the address from a timer. That is another page than
        // the one the frame shows, and it is not the driver that loads it: a reload of the
        // answer would post the form again.
        let (script, sent) = Script::new(moving(Moving {
            next: |n| (n < 3).then(|| "http://example.org/start".into()),
            after: |n| if n == 1 { 0 } else { 700 },
            posts: |n| n == 1,
            has_reason: |_| true,
            ..Moving::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!(page.text, "Document 3.");
        let commands = sent.lock().unwrap();
        assert_eq!(documents(&commands), (3, 0));
        assert!(sent_with(&commands, "Page.reload").is_empty());
        drop(commands);

        // The page that comes back is one a load of its address brings. When it goes on loading
        // itself again it is read as it stands.
        let (script, sent) = Script::new(moving(Moving {
            next: |_| Some("http://example.org/start".into()),
            posts: |n| n == 1,
            ..Moving::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!(page.text, "Document 3.");
        assert_eq!(page.refused, ["http://example.org/start: not loaded again"]);
        assert_eq!(documents(&sent.lock().unwrap()), (3, 1));

        // A form whose answer is no document leaves the page what it was: one that loads itself
        // again from its timer is read as it stands. The form is sent once.
        let mut inner = browser(Served {
            timers: vec![Timer {
                at: 700,
                events: document_request(3, "http://example.org/start").to_vec(),
            }],
            after: vec![(100, {
                let mut form = document_request(2, "http://example.org/form");
                for event in &mut form {
                    event["params"]["request"]["method"] = json!("POST");
                }
                form.to_vec()
            })],
            ..Served::default()
        });
        let (script, sent) = Script::new(move |command: &Value| {
            if is_question(command) {
                return vec![
                    json!({ "id": command["id"], "result": { "result": { "value": false } } }),
                ];
            }
            let mut out = inner(command);
            if let Some(n) = command["params"]["requestId"]
                .as_str()
                .and_then(|id| id.strip_prefix("f-"))
                .filter(|n| *n != "doc")
            {
                out.push(given_up(&format!("L{n}")));
            }
            out
        });
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!(page.text, "# Heading\nBody text.");
        assert_eq!(page.refused, ["http://example.org/start: not loaded again"]);
        assert_eq!(documents(&sent.lock().unwrap()), (2, 1));

        // An address that was loaded twice still takes a form.
        let (script, sent) = Script::new(moving(Moving {
            next: |n| (n < 3).then(|| "http://example.org/start".into()),
            posts: |n| n == 2,
            ..Moving::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!(page.text, "Document 3.");
        assert_eq!(documents(&sent.lock().unwrap()), (3, 0));

        // A form counts as a move. A page that wants to post one after five moves is not at its
        // end, wherever the form goes.
        let (script, sent) = Script::new(moving(Moving {
            next: |n| Some(format!("http://example.org/{}", n.min(MAX_MOVES))),
            posts: |n| n > MAX_MOVES,
            ..Moving::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        assert!(matches!(
            read(&mut cdp, &opts, deadline()),
            Err(Failure::Astray { .. })
        ));
        assert_eq!(documents(&sent.lock().unwrap()), (1 + MAX_MOVES, 1));
    }

    /// The page asks for the n-th document while it still waits for the one it asked for as the
    /// m-th, which the engine gives up then. It holds that one a moment later, when it has told
    /// of the next: the order Chrome was seen to use.
    fn asked_over(m: usize, first: &str, n: usize, next: &str) -> Vec<Value> {
        let [asked, held] = document_request(m, first);
        let [asked_next, held_next] = document_request(n, next);
        let given_up = given_up(&format!("L{m}"));
        vec![asked, given_up, asked_next, held, held_next]
    }

    /// A browser that serves a page, does something of its own at the first look `at` that many
    /// milliseconds after the page was asked for, and shows the document "Document 9." for the
    /// request "f-9" 700 ms after it was let through. The page may be asked nothing in between.
    fn goes_on_to_the_ninth(
        served: Served,
        at: u64,
        asks: Vec<Value>,
        mut also: impl FnMut(&Value) -> Option<Vec<Value>>,
    ) -> impl FnMut(&Value) -> Vec<Value> {
        let mut inner = browser(served);
        let mut asks = Some(asks);
        let mut began: Option<Instant> = None;
        let mut arrives: Option<Instant> = None;
        move |command: &Value| {
            assert!(
                command["method"] != "Runtime.evaluate"
                    || arrives.is_none_or(|at| at <= Instant::now()),
                "a page was asked something on its way to another document"
            );
            if command["method"] == "Page.navigate" {
                began = Some(Instant::now());
            }
            if let Some(out) = also(command) {
                return out;
            }
            if command["params"]["requestId"] == "f-9" {
                arrives = Some(Instant::now() + Duration::from_millis(700));
                let mut out = document_shown(9, "http://example.org/next");
                for message in &mut out {
                    message["after"] = json!(700);
                }
                out.push(json!({ "id": command["id"], "result": {} }));
                return out;
            }
            if arrives.is_some() && is_reading(command) {
                let value = json!({ "title": "", "text": "Document 9.", "truncated": false,
                                    "links": [], "html_bytes": 11 });
                return vec![json!({ "id": command["id"],
                                    "result": { "result": { "type": "string", "value": value.to_string() } } })];
            }
            let mut out = inner(command);
            if is_look(command) && began.is_some_and(|b| b.elapsed() >= Duration::from_millis(at)) {
                // What the page did before the look comes before the answer to it.
                out.splice(0..0, asks.take().unwrap_or_default());
            }
            out
        }
    }

    /// A page that loads itself once more, and what the browser does about that request.
    fn loaded_twice() -> (Served, impl FnMut(&Value) -> Option<Vec<Value>>) {
        let start = "http://example.org/start";
        let served = Served {
            extra: document_request(2, start).to_vec(),
            ..Served::default()
        };
        (served, move |command| {
            (command["params"]["requestId"] == "f-2").then(|| {
                let mut out = vec![json!({ "id": command["id"], "result": {} })];
                out.extend(document_shown(2, start));
                out
            })
        })
    }

    #[test]
    fn a_move_that_began_after_the_one_that_is_given_up_goes_on() {
        // The page was loaded twice. It asks for a third load and goes elsewhere in the next
        // moment. The engine holds the first of the two when it was given up, and the driver has
        // nothing to decide on it.
        let (twice, second_load) = loaded_twice();
        let (script, sent) = Script::new(goes_on_to_the_ninth(
            twice,
            200,
            asked_over(3, "http://example.org/start", 9, "http://example.org/next"),
            second_load,
        ));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
        assert_eq!(page.text, "Document 9.");
        assert!(page.refused.is_empty(), "{:?}", page.refused);
        assert_eq!(documents(&sent.lock().unwrap()), (3, 1));

        // A page that is held for its timer does the same. The engine may hold the first request
        // in time as well, and then it is the driver that gives it up. The page is not asked why
        // it wanted to be loaded again, and is not loaded: that would call it back. An element
        // that is waited for and is not there is no reason to either.
        let mut in_time = document_request(2, "http://example.org/start").to_vec();
        in_time.push(given_up("L2"));
        in_time.extend(document_request(9, "http://example.org/next"));
        let late = asked_over(2, "http://example.org/start", 9, "http://example.org/next");
        for (asks, noted) in [(late, false), (in_time, true)] {
            for selector in ["", "#ready"] {
                let (script, sent) = Script::new(goes_on_to_the_ninth(
                    Served {
                        timers: vec![Timer {
                            at: 60_000,
                            events: vec![],
                        }],
                        selector_at: 1000,
                        ..Served::default()
                    },
                    800,
                    asks.clone(),
                    |_| None,
                ));
                let mut cdp = Cdp::new(Box::new(script));
                let mut opts = options("http://example.org/start");
                opts.wait_selector = selector.into();
                let page = read(&mut cdp, &opts, deadline()).unwrap();
                assert_eq!(page.text, "Document 9.", "{selector:?}");
                let trace = ["http://example.org/start: not loaded again"];
                assert_eq!(page.refused, trace[..usize::from(noted)]);
                let commands = sent.lock().unwrap();
                assert_eq!(documents(&commands), (2, 1));
                assert!(sent_with(&commands, "Page.reload").is_empty());
                assert!(!commands.iter().any(is_question));
            }
        }
    }

    /// The same browser, for a page that asks for `url` as well while it is on its way. The engine
    /// holds that request so many milliseconds before the next document is there, or when it has
    /// shown it when that is 0. The document takes longer to load than a page is quiet.
    fn asked_before_it_was_left(
        mut inner: impl FnMut(&Value) -> Vec<Value>,
        url: &'static str,
        before: u64,
    ) -> impl FnMut(&Value) -> Vec<Value> {
        move |command: &Value| {
            let mut out = inner(command);
            if command["params"]["requestId"] == "f-9" {
                let mut asks = document_request(10, url);
                for message in &mut asks {
                    message["after"] = json!(700 - before);
                }
                let [asked, held] = asks;
                let shown = |m: &Value| m["method"] == "Page.frameNavigated";
                let at = out.iter().position(shown).unwrap();
                for message in &mut out[at + 1..] {
                    message["after"] = json!(1400);
                }
                out.insert(at + 1, held);
                out.insert(at, asked);
            }
            out
        }
    }

    #[test]
    fn what_a_page_asked_for_before_it_was_left_is_no_move_of_the_next_one() {
        // A timer of the page asks for it again every few milliseconds, and the frame is on its
        // way to the second load when it asks for a third. That is one too many, also while the
        // second is not there yet. The wait goes on for it, though the page that is there has had
        // its time by then. The document that comes has asked for nothing: it goes on loading,
        // and is waited for from its own load event.
        let next = "http://example.org/next";
        for before in [0, 50] {
            let asks = document_request(9, next).to_vec();
            let (script, sent) = Script::new(asked_before_it_was_left(
                goes_on_to_the_ninth(Served::default(), 200, asks, |_| None),
                next,
                before,
            ));
            let mut cdp = Cdp::new(Box::new(script));
            let began = Instant::now();
            let page = read(&mut cdp, &options(next), deadline()).unwrap();
            assert_eq!((page.text.as_str(), page.settled), ("Document 9.", "quiet"));
            assert!(began.elapsed() >= Duration::from_millis(200 + 1400) + QUIET);
            assert_eq!(page.refused, ["http://example.org/next: not loaded again"]);
            assert_eq!(documents(&sent.lock().unwrap()), (2, 1));
        }

        // A browser would go on to any other address it asked for in that moment. One that was
        // loaded twice is not followed, and what is there is not where the page ends.
        let (twice, second_load) = loaded_twice();
        let asks = document_request(9, next).to_vec();
        let (script, sent) = Script::new(asked_before_it_was_left(
            goes_on_to_the_ninth(twice, 200, asks, second_load),
            "http://example.org/start",
            0,
        ));
        let mut cdp = Cdp::new(Box::new(script));
        match read(&mut cdp, &options("http://example.org/start"), deadline()) {
            Err(Failure::Astray { url }) => assert_eq!(url, "http://example.org/start"),
            other => panic!("{other:?}"),
        }
        assert_eq!(documents(&sent.lock().unwrap()), (3, 1));
    }

    #[test]
    fn a_page_on_its_way_to_an_address_is_not_sent_there_again() {
        // The page asks for itself before it has been parsed, and once more as its second load is
        // about to be there. That one is given up, and the fetch does not end with it: the frame
        // goes on to the second load.
        let next = "http://example.org/next";
        let asks = document_request(9, next).to_vec();
        let mut inner = asked_before_it_was_left(
            goes_on_to_the_ninth(Served::default(), 60_000, vec![], |_| None),
            next,
            50,
        );
        let (script, sent) = Script::new(move |command: &Value| {
            let mut out = inner(command);
            if command["method"] == "Page.navigate" {
                out.retain(|m| {
                    m["method"] != "Page.domContentEventFired"
                        && m["method"] != "Page.loadEventFired"
                });
                out.extend(asks.clone());
            }
            out
        });
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options(next), deadline()).unwrap();
        assert_eq!(page.text, "Document 9.");
        assert_eq!(page.refused, ["http://example.org/next: not loaded again"]);
        assert_eq!(documents(&sent.lock().unwrap()), (2, 1));

        // Another address counts as well while it is on its way. This one was loaded before, so a
        // second request for it now would be for a third load. The engine need not tell what
        // became of a request the page gave up for the next.
        let start = "http://example.org/start";
        let served = Served {
            extra: document_request(2, next).to_vec(),
            ..Served::default()
        };
        let (script, sent) = Script::new(asked_before_it_was_left(
            goes_on_to_the_ninth(served, 60_000, vec![], move |command| {
                let mut out = vec![json!({ "id": command["id"], "result": {} })];
                match command["params"]["requestId"].as_str() {
                    Some("f-2") => {
                        out.extend(document_shown(2, next));
                        out.extend(document_request(3, start));
                    }
                    Some("f-3") => {
                        out.extend(document_shown(3, start));
                        out.extend(document_request(4, "http://example.org/other"));
                    }
                    Some("f-4") => out.extend(document_request(9, next)),
                    _ => return None,
                }
                Some(out)
            }),
            next,
            50,
        ));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options(start), deadline()).unwrap();
        assert_eq!((page.text.as_str(), page.settled), ("Document 9.", "quiet"));
        assert_eq!(page.refused, ["http://example.org/next: not loaded again"]);
        assert_eq!(documents(&sent.lock().unwrap()), (5, 1));
    }

    #[test]
    fn a_page_that_asked_for_itself_is_asked_nothing_until_that_is_decided() {
        // The engine holds the request a while after the page has sent it. The page is not held
        // for a timer, so it will be loaded again.
        let next = "http://example.org/next";
        let [asked, mut held] = document_request(9, next);
        held["after"] = json!(300);
        let mut holds: Option<Instant> = None;
        let asks = vec![asked, held];
        let (script, sent) = Script::new(goes_on_to_the_ninth(
            Served::default(),
            200,
            asks,
            move |command| {
                // The look at which it asks is answered in the same moment.
                let at = *holds.get_or_insert_with(Instant::now);
                let since = at.elapsed().as_millis();
                assert!(
                    command["method"] != "Runtime.evaluate" || !(320..480).contains(&since),
                    "the page was asked something {since} ms after it was loaded"
                );
                None
            },
        ));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options(next), deadline()).unwrap();
        assert_eq!(page.text, "Document 9.");
        assert_eq!(documents(&sent.lock().unwrap()), (2, 0));
    }

    /// A page that is held for a timer.
    fn held_for_a_timer() -> Served {
        Served {
            timers: vec![Timer {
                at: 60_000,
                events: vec![],
            }],
            ..Served::default()
        }
    }

    /// The answer of a page to a question of the driver's.
    fn says_yes(command: &Value) -> Value {
        json!({ "id": command["id"], "result": { "result": { "value": true } } })
    }

    #[test]
    fn a_page_that_goes_on_asking_for_itself_gets_the_load_that_was_ordered() {
        // The page has a reason, and a script of it asks for it over and over: as its request
        // before is held, and once more as the driver has ordered the load. The engine gives that
        // one up for the load, begins it a moment later, and heeds no script of the page from then
        // on. It may hold a request of the page before it tells what comes next, or after that.
        let next = "http://example.org/next";
        for held_in_time in [true, false] {
            let mut asks = asked_by_script(2, next).to_vec();
            asks.extend(asked_by_script(3, next).into_iter().take(1));
            let mut asked_why = 0;
            let mut ordered = false;
            let (script, sent) = Script::new(goes_on_to_the_ninth(
                held_for_a_timer(),
                800,
                asks,
                move |command| {
                    if is_question(command) {
                        asked_why += 1;
                        assert_eq!(asked_why, 1, "the page was asked for its reason again");
                        let [_, held] = asked_by_script(3, next);
                        let mut out = vec![says_yes(command)];
                        out.insert(if held_in_time { 0 } else { 1 }, held);
                        return Some(out);
                    }
                    if command["method"] == "Page.reload" {
                        ordered = true;
                        let done = json!({ "id": command["id"], "result": {} });
                        let [asked, held] = asked_by_script(4, next);
                        let mut out = vec![done, asked, given_up("L4")];
                        out.insert(if held_in_time { 2 } else { 3 }, held);
                        for mut message in document_request(9, next) {
                            message["after"] = json!(300);
                            out.push(message);
                        }
                        return Some(out);
                    }
                    assert!(
                        !ordered || command["method"] != "Runtime.evaluate",
                        "the page was asked something as its load was about to begin"
                    );
                    ordered &= command["params"]["requestId"] != "f-9";
                    None
                },
            ));
            let mut cdp = Cdp::new(Box::new(script));
            let page = read(&mut cdp, &options(next), deadline()).unwrap();
            assert_eq!(page.text, "Document 9.");
            assert!(page.refused.is_empty(), "{:?}", page.refused);
            let commands = sent.lock().unwrap();
            assert_eq!(documents(&commands), (2, 3));
            assert_eq!(sent_with(&commands, "Page.reload").len(), 1);
        }
    }

    #[test]
    fn a_page_is_not_loaded_again_for_what_the_page_before_it_asked_for() {
        // The page is held for its timer. It asks for itself and goes elsewhere as it is looked
        // at, and the next document is there before the look is answered.
        let next = "http://example.org/next";
        let mut inner = browser(held_for_a_timer());
        let mut asks = Some(());
        let mut began: Option<Instant> = None;
        let (script, sent) = Script::new(move |command: &Value| {
            if command["method"] == "Page.navigate" {
                began = Some(Instant::now());
            }
            let mut out = inner(command);
            let at = Duration::from_millis(800);
            if is_look(command) && began.is_some_and(|b| b.elapsed() >= at) && asks.take().is_some()
            {
                for message in &mut out {
                    message["after"] = json!(300);
                }
                let itself = asked_by_script(2, "http://example.org/start");
                let elsewhere = asked_by_script(3, next);
                out.splice(0..0, itself.into_iter().chain(elsewhere));
            }
            if command["params"]["requestId"] == "f-3" {
                out.extend(document_shown(3, next));
            }
            out
        });
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
        assert_eq!((page.final_url.as_str(), page.settled), (next, "quiet"));
        let commands = sent.lock().unwrap();
        assert_eq!(documents(&commands), (2, 1));
        assert!(sent_with(&commands, "Page.reload").is_empty());
        assert!(!commands.iter().any(is_question));
    }

    #[test]
    fn a_request_for_itself_that_the_engine_does_not_hold_is_a_move() {
        // The page's own service worker answers it, and takes longer than a page has to go quiet.
        // The engine tells of the request and never holds it. The page asks once while it starts,
        // and once when it is held for a timer. The timers of the document that comes are looked at
        // in the first case only: a fetch waits for the timers of one document.
        let start = "http://example.org/start";
        let mut opts = options(start);
        opts.settle = Duration::from_millis(900);
        for (served, at, counted) in [
            (Served::default(), 100, true),
            (held_for_a_timer(), 700, false),
        ] {
            let mut inner = browser(served);
            let mut began: Option<Instant> = None;
            let mut comes: Option<Instant> = None;
            let looks = Arc::new(Mutex::new(0));
            let looked = looks.clone();
            let (script, sent) = Script::new(move |command: &Value| {
                let now = Instant::now();
                if command["method"] == "Page.navigate" {
                    began = Some(now);
                }
                if is_reading(command) {
                    assert!(
                        comes.is_some_and(|at| at <= now),
                        "the page was read on its way to another document"
                    );
                    let value = json!({ "title": "", "text": "The app.", "truncated": false,
                                        "links": [], "html_bytes": 8 });
                    return vec![json!({ "id": command["id"],
                                        "result": { "result": { "type": "string", "value": value.to_string() } } })];
                }
                if is_look(command) && comes.is_some_and(|at| at <= now) {
                    *looked.lock().unwrap() += 1;
                }
                let mut out = inner(command);
                let due = began.is_some_and(|b| now - b >= Duration::from_millis(at));
                if is_look(command) && due && comes.is_none() {
                    comes = Some(now + Duration::from_millis(1200));
                    let mut shown = document_shown(9, start);
                    for message in &mut shown {
                        message["after"] = json!(1200);
                    }
                    out.insert(0, asked_by_script(9, start)[0].clone());
                    out.extend(shown);
                }
                out
            });
            let mut cdp = Cdp::new(Box::new(script));
            let page = read(&mut cdp, &opts, deadline()).unwrap();
            assert_eq!((page.text.as_str(), page.settled), ("The app.", "quiet"));
            assert_eq!(documents(&sent.lock().unwrap()), (1, 0));
            assert_eq!(*looks.lock().unwrap() > 0, counted);
        }
    }

    #[test]
    fn a_load_that_was_ordered_may_give_way_to_a_document_the_page_made_up() {
        // The fetch ends there, and waits for no answer to a request that was not made.
        let asks = document_request(2, "http://example.org/next").to_vec();
        let (script, _) = Script::new(goes_on_to_the_ninth(
            held_for_a_timer(),
            800,
            asks,
            |command| {
                if is_question(command) {
                    return Some(vec![says_yes(command)]);
                }
                (command["method"] == "Page.reload").then(|| {
                    let frame = json!({ "id": "frame", "loaderId": "L7", "url": "about:blank" });
                    vec![
                        json!({ "id": command["id"], "result": {} }),
                        event("Page.frameNavigated", json!({ "frame": frame })),
                        event("Page.loadEventFired", json!({})),
                    ]
                })
            },
        ));
        let mut cdp = Cdp::new(Box::new(script));
        assert!(matches!(
            read(&mut cdp, &options("http://example.org/next"), deadline()),
            Err(Failure::Navigation { refused: true, .. })
        ));
    }

    #[test]
    fn a_page_that_goes_elsewhere_as_it_is_asked_for_its_reason_is_not_called_back() {
        // The page asks for itself, and is asked why. It goes elsewhere before it says so: the
        // engine keeps the question, and the next document answers it.
        let [asked, held] = document_request(2, "http://example.org/start");
        let mut question = None;
        let (script, sent) = Script::new(goes_on_to_the_ninth(
            Served {
                timers: vec![Timer {
                    at: 60_000,
                    events: vec![],
                }],
                ..Served::default()
            },
            800,
            vec![asked, held],
            move |command| {
                if is_question(command) {
                    question = Some(command["id"].clone());
                    return Some(document_request(8, "http://example.org/next").to_vec());
                }
                if command["params"]["requestId"] == "f-8" {
                    let mut out = document_shown(8, "http://example.org/next");
                    // The document is there, and has not loaded yet.
                    out.insert(
                        2,
                        json!({ "id": question.take(), "result": { "result": { "value": true } } }),
                    );
                    out.push(json!({ "id": command["id"], "result": {} }));
                    return Some(out);
                }
                None
            },
        ));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
        assert_eq!(page.final_url, "http://example.org/next");
        let commands = sent.lock().unwrap();
        assert_eq!(documents(&commands), (2, 1));
        assert!(sent_with(&commands, "Page.reload").is_empty());
    }

    #[test]
    fn an_address_that_brought_no_document_was_not_loaded() {
        // The page asks for its download three times. The engine gives each of them up as it sees
        // that this is no document, and the page stays what it was.
        let mut inner = browser(Served {
            after: (2..5)
                .map(|n| {
                    let asked = document_request(n, "http://example.org/file");
                    (n as u64 * 100, asked.to_vec())
                })
                .collect(),
            ..Served::default()
        });
        let (script, sent) = Script::new(move |command: &Value| {
            let mut out = inner(command);
            if command["method"] == "Fetch.continueRequest" {
                let id = command["params"]["requestId"].as_str().unwrap();
                out.extend((id != "f-doc").then(|| given_up(&id.replace("f-", "L"))));
            }
            out
        });
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
        assert_eq!(page.text, "# Heading\nBody text.");
        assert!(page.refused.is_empty(), "{:?}", page.refused);
        assert_eq!(documents(&sent.lock().unwrap()), (4, 0));

        // It goes on asking for its next document before the answer to the first request is there.
        // Each time the engine gives up the request before, and holds some of them only then:
        // those are no moves at all.
        let next = "http://example.org/next";
        let mut asks = asked_over(6, next, 7, next);
        asks.extend(asked_over(8, next, 9, next));
        asks.insert(5, given_up("L7"));
        let (script, sent) =
            Script::new(goes_on_to_the_ninth(Served::default(), 200, asks, |_| None));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
        assert_eq!(page.text, "Document 9.");
        assert!(page.refused.is_empty(), "{:?}", page.refused);
        assert_eq!(documents(&sent.lock().unwrap()), (3, 2));
    }

    #[test]
    fn a_page_that_keeps_sending_its_frame_on_is_a_failure() {
        // A new address every time: the first document and five moves.
        let (script, sent) = Script::new(moving(Moving {
            next: |n| Some(format!("http://example.org/{n}")),
            ..Moving::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let mut page = Page::default();
        match super::read(
            &mut cdp,
            &options("http://example.org/start"),
            deadline(),
            &mut page,
        ) {
            Err(Failure::Astray { url }) => assert_eq!(url, "http://example.org/6"),
            other => panic!("{other:?}"),
        }
        // The trace of a fetch that failed says which move was not followed.
        assert_eq!(page.refused, ["http://example.org/6: not followed"]);
        let commands = sent.lock().unwrap();
        assert_eq!(documents(&commands), (1 + MAX_MOVES, 1));
        assert!(readings(&commands).is_empty());
        drop(commands);

        // So does a page that posts a form each time.
        let (script, sent) = Script::new(moving(Moving {
            next: |n| Some(format!("http://example.org/{n}")),
            posts: |_| true,
            ..Moving::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        match read(&mut cdp, &options("http://example.org/start"), deadline()) {
            Err(Failure::Astray { url }) => assert_eq!(url, "http://example.org/6"),
            other => panic!("{other:?}"),
        }
        assert_eq!(documents(&sent.lock().unwrap()), (1 + MAX_MOVES, 1));

        // Two pages that send the frame to each other: neither is loaded a third time.
        let (script, sent) = Script::new(moving(Moving {
            next: |n| {
                Some(if n % 2 == 1 {
                    "http://example.org/other".into()
                } else {
                    "http://example.org/start".into()
                })
            },
            ..Moving::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        match read(&mut cdp, &options("http://example.org/start"), deadline()) {
            Err(Failure::Astray { url }) => assert_eq!(url, "http://example.org/start"),
            other => panic!("{other:?}"),
        }
        assert_eq!(documents(&sent.lock().unwrap()), (4, 1));

        // Five moves that come to an end are followed to it.
        let (script, sent) = Script::new(moving(Moving {
            next: |n| (n <= MAX_MOVES).then(|| format!("http://example.org/{n}")),
            ..Moving::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
        assert_eq!(
            (page.text.as_str(), page.final_url.as_str()),
            ("Document 6.", "http://example.org/5")
        );
        assert!(page.refused.is_empty(), "{:?}", page.refused);
        assert_eq!(documents(&sent.lock().unwrap()), (6, 0));
    }

    #[test]
    fn the_next_hop_of_a_redirect_is_no_move() {
        // The page's own move is answered with one redirect after another. The hops are judged
        // by the guard like every request, and are not counted as moves.
        let mut inner = browser(Served {
            extra: vec![event(
                "Fetch.requestPaused",
                json!({ "requestId": "f-2", "frameId": "frame", "request": { "url": "http://example.org/hop" }, "resourceType": "Document" }),
            )],
            ..Served::default()
        });
        let mut hops = 0;
        let (script, sent) = Script::new(move |command: &Value| {
            let mut out = inner(command);
            let id = command["params"]["requestId"].as_str().unwrap_or("");
            if command["method"] == "Fetch.continueRequest" && id == "f-2" && hops < 8 {
                hops += 1;
                out.push(event(
                    "Fetch.requestPaused",
                    json!({ "requestId": "f-2", "redirectedRequestId": "f-2", "frameId": "frame",
                            "request": { "url": "http://example.org/hop" }, "resourceType": "Document" }),
                ));
            }
            out
        });
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
        assert!(page.refused.is_empty(), "{:?}", page.refused);
        assert_eq!(documents(&sent.lock().unwrap()), (10, 0));
    }

    #[test]
    fn an_address_a_redirect_leads_to_counts_once_for_the_move() {
        // The site answers each request that `which` names with a redirect to `to`.
        let redirected = |which: fn(usize) -> bool, to: &'static str, page: Moving| {
            let mut inner = moving(page);
            let mut done = 0;
            move |command: &Value| {
                let id = command["params"]["requestId"].as_str().unwrap_or("");
                let n = id.strip_prefix("f-").and_then(|n| n.parse().ok());
                let n = n.unwrap_or(0);
                if command["method"] == "Fetch.continueRequest" && n > done && which(n) {
                    done = n;
                    // The engine sends the same request on, and a form is not posted again.
                    let [sent, mut hop] = document_request(n, to);
                    hop["params"]["redirectedRequestId"] = json!(id);
                    return vec![json!({ "id": command["id"], "result": {} }), sent, hop];
                }
                inner(command)
            }
        };

        // It sets a cookie and redirects to the same address, and the page then loads itself
        // again to get through. That is the second load of the address, and not the third.
        let (script, sent) = Script::new(redirected(
            |n| n == 1,
            "http://example.org/start",
            Moving {
                next: |n| (n == 1).then(|| "http://example.org/start".into()),
                ..Moving::default()
            },
        ));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
        assert_eq!(page.text, "Document 2.");
        assert!(page.refused.is_empty(), "{:?}", page.refused);
        assert_eq!(documents(&sent.lock().unwrap()), (3, 0));

        // It redirects to the page proper, which goes on loading itself again. The redirect
        // brought its first load.
        let (script, sent) = Script::new(redirected(
            |n| n == 1,
            "http://example.org/page",
            Moving {
                next: |_| Some("http://example.org/page".into()),
                address: |_| "http://example.org/page",
                ..Moving::default()
            },
        ));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
        assert_eq!(page.text, "Document 2.");
        assert_eq!(page.refused, ["http://example.org/page: not loaded again"]);
        assert_eq!(documents(&sent.lock().unwrap()), (3, 1));

        // The page proper goes on asking for the address that redirects to it. That one was asked
        // for twice as well.
        let (script, sent) = Script::new(redirected(
            |_| true,
            "http://example.org/page",
            Moving {
                next: |_| Some("http://example.org/start".into()),
                address: |_| "http://example.org/page",
                ..Moving::default()
            },
        ));
        let mut cdp = Cdp::new(Box::new(script));
        match read(&mut cdp, &options("http://example.org/start"), deadline()) {
            Err(Failure::Astray { url }) => assert_eq!(url, "http://example.org/start"),
            other => panic!("{other:?}"),
        }
        assert_eq!(documents(&sent.lock().unwrap()), (4, 1));

        // It was loaded twice, and goes to an address that redirects back to it. Where the site
        // sends a move is not the page's doing, and is followed.
        let (script, sent) = Script::new(redirected(
            |n| n == 3,
            "http://example.org/start",
            Moving {
                next: |n| match n {
                    1 => Some("http://example.org/start".into()),
                    2 => Some("http://example.org/away".into()),
                    _ => None,
                },
                ..Moving::default()
            },
        ));
        let mut cdp = Cdp::new(Box::new(script));
        let page = read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
        assert_eq!(page.text, "Document 3.");
        assert!(page.refused.is_empty(), "{:?}", page.refused);
        assert_eq!(documents(&sent.lock().unwrap()), (4, 0));

        // The page posts a form, and the site redirects from there to the page proper. That one
        // is what a load of its address brings: when a timer loads it again, it is read as it
        // stands.
        let (script, sent) = Script::new(redirected(
            |n| n == 2,
            "http://example.org/page",
            Moving {
                next: |n| {
                    let form = "http://example.org/form";
                    let page = "http://example.org/page";
                    Some(if n == 1 { form } else { page }.into())
                },
                after: |n| if n == 1 { 0 } else { 700 },
                posts: |n| n == 1,
                address: |n| {
                    if n == 1 {
                        ""
                    } else {
                        "http://example.org/page"
                    }
                },
                ..Moving::default()
            },
        ));
        let mut cdp = Cdp::new(Box::new(script));
        let mut opts = options("http://example.org/start");
        opts.deferred = Duration::from_secs(8);
        let page = read(&mut cdp, &opts, deadline()).unwrap();
        assert_eq!(page.text, "Document 2.");
        assert_eq!(page.refused, ["http://example.org/page: not loaded again"]);
        assert_eq!(documents(&sent.lock().unwrap()), (3, 1));
    }

    #[test]
    fn a_frame_stays_where_it_is_while_the_page_is_read() {
        for (address, redirect) in [
            ("http://example.org/next", Value::Null),
            // The next hop of a move that was let through before.
            ("http://example.org/hop", json!("f-8")),
            // An address the guard refuses would take the frame to the engine's own page.
            ("http://10.0.0.1/secret", Value::Null),
        ] {
            let mut inner = browser(Served::default());
            let (script, sent) = Script::new(move |command: &Value| {
                let mut out = inner(command);
                // The page sends its frame on after its answer was checked and before the
                // reader runs.
                if command["method"] == "Page.createIsolatedWorld" {
                    let mut params = json!({ "requestId": "f-9", "frameId": "frame", "request": { "url": address }, "resourceType": "Document" });
                    if !redirect.is_null() {
                        params["redirectedRequestId"] = redirect.clone();
                    }
                    out.insert(0, event("Fetch.requestPaused", params));
                }
                out
            });
            let mut cdp = Cdp::new(Box::new(script));
            let page = read(&mut cdp, &options("http://example.org/start"), deadline()).unwrap();
            assert_eq!(page.text, "# Heading\nBody text.");
            assert_eq!(
                page.refused,
                [format!("{address}: not followed while the page was read")]
            );
            let sent = sent.lock().unwrap();
            let given_up = sent_with(&sent, "Fetch.failRequest");
            assert_eq!(given_up.len(), 1);
            assert_eq!(
                given_up[0]["params"],
                json!({ "requestId": "f-9", "errorReason": "Aborted" })
            );
        }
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
    fn a_fetch_ends_when_its_time_is_over() {
        // Each document is there in time and sends the frame on to the next one.
        let (script, _) = Script::new(moving(Moving {
            next: |n| Some(format!("http://example.org/{n}")),
            takes: |_| 400,
            ..Moving::default()
        }));
        let mut cdp = Cdp::new(Box::new(script));
        let time = Instant::now() + Duration::from_secs(1);
        match read(&mut cdp, &options("http://example.org/start"), time) {
            Err(Failure::Timeout(text)) => {
                assert_eq!(text, "the page took longer than the time this fetch has")
            }
            other => panic!("{other:?}"),
        }
        assert!(time.elapsed() < Duration::from_millis(300));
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
                return vec![thrown(command)];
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
        let asked: Vec<&str> = readings(&sent)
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
