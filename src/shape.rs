//! Turning what was collected from a page into the files the keeper stores.
//!
//! Every file is a function of the page alone: nothing that differs between two reads of an
//! unchanged page (a time, a count of requests, the browser's version) goes into one, so an
//! unchanged page is stored as the same version.

use crate::contract::File;
use crate::session::{is_html, Captured, Page};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::rc::Rc;

pub const PACKAGE_SCHEMA: &str = "tided.capture-package/v1";
pub const DATA_SCHEMA: &str = "tided.browser-data/v1";
const MAX_OUTLINE_LINES: usize = 1500;
const MAX_NAME_CHARS: usize = 200;

/// Cuts text to at most `max` bytes at a character boundary.
pub fn clip(text: &str, max: usize) -> (&str, bool) {
    if text.len() <= max {
        return (text, false);
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}

fn lines(text: &str) -> Vec<u8> {
    let mut out = text.as_bytes().to_vec();
    if !out.is_empty() && !out.ends_with(b"\n") {
        out.push(b'\n');
    }
    out
}

/// Text as a file of whole lines, held to `max` bytes with its closing line end counted. The
/// second value says whether text was cut to fit.
fn text_file(text: &str, max: usize) -> (Vec<u8>, bool) {
    let whole = lines(text);
    if whole.len() <= max {
        return (whole, false);
    }
    (lines(clip(text, max.saturating_sub(1)).0), true)
}

fn pretty(value: &impl Serialize) -> Vec<u8> {
    let mut out = serde_json::to_vec_pretty(value).unwrap_or_default();
    out.push(b'\n');
    out
}

/// A buffer that takes no byte past its limit.
struct Bounded {
    out: Vec<u8>,
    max: usize,
}

impl std::io::Write for Bounded {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.out.len() + buf.len() > self.max {
            return Err(std::io::Error::other("over the limit"));
        }
        self.out.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A JSON document sorted and indented, with a closing newline, when that form fits in `max`
/// bytes. Indenting can make a document many times its size, so the form is given up as soon as
/// it passes the limit and is never built whole first.
fn pretty_within(value: &Value, max: usize) -> Option<Vec<u8>> {
    let mut bounded = Bounded {
        out: Vec::new(),
        max: max.saturating_sub(1),
    };
    serde_json::to_writer_pretty(&mut bounded, value).ok()?;
    bounded.out.push(b'\n');
    Some(bounded.out)
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn file(path: &str, content: Vec<u8>, mime: &str) -> File {
    File {
        path: path.into(),
        content,
        mime_type: mime.into(),
    }
}

/// The links of a page, one per line as `<address>\t<text>`, in a fixed order.
pub fn links(found: &[(String, String)]) -> Vec<u8> {
    let mut rows: Vec<(String, String)> = found
        .iter()
        .map(|(text, href)| {
            (
                href.clone(),
                text.split_whitespace().collect::<Vec<_>>().join(" "),
            )
        })
        .collect();
    rows.sort();
    rows.dedup();
    rows.iter()
        .map(|(href, text)| format!("{href}\t{text}\n"))
        .collect::<String>()
        .into_bytes()
}

/// The accessibility tree as an indented outline: one line per node that has a role of its
/// own, with its level when it is a heading and its name when it has one.
pub fn outline(nodes: &Value) -> String {
    let Some(list) = nodes.as_array() else {
        return String::new();
    };
    let by_id: HashMap<&str, &Value> = list
        .iter()
        .filter_map(|n| Some((n["nodeId"].as_str()?, n)))
        .collect();
    let Some(root) = list
        .iter()
        .find(|n| n.get("parentId").is_none())
        .or(list.first())
    else {
        return String::new();
    };

    let mut out = String::new();
    let mut written = 0usize;
    let mut left = 0usize;
    // (node, depth, the name of the nearest written ancestor). The name is shared: a node with
    // a long name and many children would otherwise be copied once per child.
    let mut stack: Vec<(&Value, usize, Rc<str>)> = vec![(root, 0, Rc::from(""))];
    let mut seen = std::collections::HashSet::new();
    while let Some((node, depth, above)) = stack.pop() {
        if !seen.insert(node["nodeId"].as_str().unwrap_or("")) {
            continue;
        }
        let role = node["role"]["value"].as_str().unwrap_or("");
        let name: String = node["name"]["value"]
            .as_str()
            .unwrap_or("")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let ignored = node["ignored"].as_bool() == Some(true);
        // A node with no role of its own, and text that only repeats the node it sits in.
        let passed_over = ignored
            || matches!(
                role,
                "" | "none" | "generic" | "InlineTextBox" | "LineBreak" | "ListMarker"
            )
            || (role == "StaticText" && (name.is_empty() || name == *above));
        let (child_depth, child_above) = if passed_over {
            (depth, above)
        } else {
            if written < MAX_OUTLINE_LINES {
                out.push_str(&"  ".repeat(depth.min(40)));
                out.push_str(role);
                let level = node["properties"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|p| p["name"] == "level")
                    .and_then(|p| p["value"]["value"].as_u64());
                if let Some(level) = level {
                    out.push_str(&format!("[{level}]"));
                }
                if !name.is_empty() {
                    let short: String = name.chars().take(MAX_NAME_CHARS).collect();
                    out.push_str(&format!(" {}", Value::String(short)));
                }
                out.push('\n');
                written += 1;
            } else {
                left += 1;
            }
            (depth + 1, Rc::from(name))
        };
        for id in node["childIds"].as_array().into_iter().flatten().rev() {
            if let Some(child) = id.as_str().and_then(|id| by_id.get(id)) {
                stack.push((child, child_depth, child_above.clone()));
            }
        }
    }
    if left > 0 {
        out.push_str(&format!("({left} more nodes)\n"));
    }
    out
}

/// Why a page is not turned into files.
#[derive(Debug, PartialEq, Eq)]
pub enum Unfit {
    /// It passes the byte limit in a form that cannot be cut.
    TooLarge(String),
    /// The rendered HTML was asked for and was not collected.
    NoHtml(String),
}

/// The rendered HTML of a page, held to the byte limit.
fn html_within(page: &Page, max_bytes: usize) -> Result<Option<&str>, Unfit> {
    match page.html.as_deref() {
        None => Ok(None),
        Some(html) if page.html_truncated || html.len() > max_bytes => {
            Err(Unfit::TooLarge(format!(
                "{}: the rendered page exceeds the bytes_per_fetch limit ({max_bytes} bytes)",
                page.final_url
            )))
        }
        Some(html) => Ok(Some(html)),
    }
}

/// What a snapshot is made of.
pub struct Snapshot {
    pub files: Vec<File>,
    pub content_type: String,
    pub truncated: bool,
}

/// The files of `capture = "snapshot"`: the page under the name `index`, shaped as asked, and
/// the rendered HTML beside it when it is kept.
pub fn snapshot(
    page: &Page,
    shape: &str,
    keep_raw: bool,
    max_bytes: usize,
) -> Result<Snapshot, Unfit> {
    let html = html_within(page, max_bytes)?;
    let (text, truncated) = text_file(&page.text, max_bytes);
    let source_mime = if page.mime.is_empty() {
        "text/html"
    } else {
        page.mime.as_str()
    };
    // A document the browser shows the source of has no rendered HTML: its text is the document.
    let whole = |truncated: bool| -> Result<Vec<u8>, Unfit> {
        if truncated {
            return Err(Unfit::TooLarge(format!(
                "{}: the document exceeds the bytes_per_fetch limit ({max_bytes} bytes)",
                page.final_url
            )));
        }
        Ok(page.text.as_bytes().to_vec())
    };
    let cut = truncated || page.text_truncated;
    // A page the engine laid out has rendered HTML. When that was asked for and the reader could
    // not collect it, there is nothing to hand over under its name.
    let no_html = || {
        Unfit::NoHtml(format!(
            "{}: the rendered HTML of the page could not be collected",
            page.final_url
        ))
    };
    let (index, content_type, truncated) = match shape {
        "json" if !is_html(&page.mime) => {
            // A document the browser shows the source of: its text is what the server sent.
            // Sorted and indented when it parses as JSON and that form fits; as served otherwise.
            let formed = match serde_json::from_str::<Value>(&page.text) {
                Ok(value) if !cut => pretty_within(&value, max_bytes),
                _ => None,
            };
            match formed {
                Some(bytes) => (bytes, "application/json".to_string(), false),
                None => (whole(cut)?, source_mime.to_string(), false),
            }
        }
        "raw" | "json" => match html {
            Some(html) => (html.as_bytes().to_vec(), "text/html".to_string(), false),
            None if is_html(&page.mime) => return Err(no_html()),
            None => (whole(cut)?, source_mime.to_string(), false),
        },
        _ => (text, "text/plain".to_string(), cut),
    };
    let mut files = vec![file("index", index, &content_type)];
    if keep_raw {
        match html {
            Some(html) => files.push(file("raw", html.as_bytes().to_vec(), "text/html")),
            None if is_html(&page.mime) => return Err(no_html()),
            // A document the browser shows the source of has no rendered form to keep.
            None => {}
        }
    }
    Ok(Snapshot {
        files,
        content_type,
        truncated,
    })
}

#[derive(Serialize)]
struct Artifact {
    path: String,
    mime_type: String,
    bytes: usize,
    sha256: String,
}

#[derive(Serialize)]
struct Features {
    http_status: u16,
    raw_bytes: usize,
    coverage_status: &'static str,
    screenshot_captured: bool,
}

#[derive(Serialize)]
struct Manifest {
    schema: &'static str,
    capture: &'static str,
    final_url: String,
    representation: &'static str,
    content_type: String,
    http_status: u16,
    #[serde(skip_serializing_if = "is_zero")]
    render_wait_ms: u64,
    driver: String,
    tools: Vec<String>,
    artifacts: Vec<Artifact>,
    features: Features,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

#[derive(Serialize)]
struct DataEntry {
    path: String,
    url: String,
    status: u16,
    bytes: usize,
    truncated: bool,
}

#[derive(Serialize)]
struct DataIndex {
    schema: &'static str,
    responses: Vec<DataEntry>,
}

/// The files of `capture = "package"`: a manifest under the name `index`, in the keeper's own
/// package schema, and beside it the text, the rendered HTML, the links, the accessibility
/// outline and the JSON the page loaded. Text and HTML are each held to `max_bytes`; the rest is
/// added while the whole stays within four times that, which is what the keeper reads back.
pub fn package(
    page: &Page,
    driver: &str,
    tools: &[String],
    render_wait_ms: u64,
    max_bytes: usize,
) -> Result<Vec<File>, Unfit> {
    let html = html_within(page, max_bytes)?;
    let (text, clipped) = text_file(&page.text, max_bytes);
    // A page whose rendered HTML the reader could not collect is packaged without it, and the
    // manifest says the package is not whole.
    let mut partial = clipped || page.text_truncated || (html.is_none() && is_html(&page.mime));
    let mut siblings = vec![file("text.txt", text, "text/plain")];
    if let Some(html) = html {
        siblings.push(file("raw.html", html.as_bytes().to_vec(), "text/html"));
    }
    let mut used: usize = siblings.iter().map(|f| f.content.len()).sum();
    let budget = max_bytes.saturating_mul(4);
    let mut add = |siblings: &mut Vec<File>, f: File| -> bool {
        if f.content.is_empty() {
            return true;
        }
        if used + f.content.len() > budget {
            return false;
        }
        used += f.content.len();
        siblings.push(f);
        true
    };
    partial |= !add(
        &mut siblings,
        file("links.txt", links(&page.links), "text/plain"),
    );
    if let Some(nodes) = &page.ax_nodes {
        partial |= !add(
            &mut siblings,
            file("outline.txt", outline(nodes).into_bytes(), "text/plain"),
        );
    }

    // The JSON the page loaded, in an order that does not depend on which answer came first.
    let mut data: Vec<&Captured> = page.data.iter().collect();
    data.sort_by(|a, b| (&a.url, &a.body).cmp(&(&b.url, &b.body)));
    data.dedup_by(|a, b| a.url == b.url && a.body == b.body);
    let mut entries = Vec::new();
    for captured in data {
        let path = format!("data-{:02}.json", entries.len() + 1);
        let entry = DataEntry {
            path: path.clone(),
            url: captured.url.clone(),
            status: captured.status,
            bytes: captured.body.len(),
            truncated: captured.truncated,
        };
        if add(
            &mut siblings,
            file(&path, captured.body.clone(), "application/json"),
        ) {
            partial |= captured.truncated;
            entries.push(entry);
        } else {
            partial = true;
        }
    }
    if !entries.is_empty() {
        partial |= !add(
            &mut siblings,
            file(
                "data.json",
                pretty(&DataIndex {
                    schema: DATA_SCHEMA,
                    responses: entries,
                }),
                "application/json",
            ),
        );
    }

    siblings.sort_by(|a, b| a.path.cmp(&b.path));
    let manifest = Manifest {
        schema: PACKAGE_SCHEMA,
        capture: "package",
        final_url: page.final_url.clone(),
        representation: "rendered_dom",
        content_type: if page.mime.is_empty() {
            "text/html".into()
        } else {
            page.mime.clone()
        },
        http_status: page.status,
        render_wait_ms,
        driver: driver.to_string(),
        tools: tools.to_vec(),
        artifacts: siblings
            .iter()
            .map(|f| Artifact {
                path: f.path.clone(),
                mime_type: f.mime_type.clone(),
                bytes: f.content.len(),
                sha256: sha256_hex(&f.content),
            })
            .collect(),
        features: Features {
            http_status: page.status,
            raw_bytes: page.html_bytes,
            coverage_status: if partial { "partial" } else { "complete" },
            screenshot_captured: false,
        },
    };
    let mut files = vec![file("index", pretty(&manifest), "application/json")];
    files.extend(siblings);
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn page() -> Page {
        Page {
            final_url: "https://example.org/a".into(),
            status: 200,
            mime: "text/html".into(),
            title: "A title".into(),
            text: "# Heading\nBody text.".into(),
            links: vec![
                ("Next  page".into(), "https://example.org/next".into()),
                ("About".into(), "https://example.org/about".into()),
                ("About".into(), "https://example.org/about".into()),
            ],
            html: Some("<!DOCTYPE html>\n<html><body>Body</body></html>".into()),
            html_bytes: 46,
            ..Page::default()
        }
    }

    fn paths(files: &[File]) -> Vec<&str> {
        files.iter().map(|f| f.path.as_str()).collect()
    }

    #[test]
    fn text_is_cut_at_a_character_boundary() {
        assert_eq!(clip("héllo", 10), ("héllo", false));
        assert_eq!(clip("héllo", 2), ("h", true));
        assert_eq!(clip("héllo", 3), ("hé", true));
        assert_eq!(clip("✓✓", 4), ("✓", true));
        assert_eq!(clip("abc", 0), ("", true));
    }

    #[test]
    fn a_snapshot_is_one_file_shaped_as_asked() {
        let p = page();
        let s = snapshot(&p, "page", false, 1 << 20).unwrap();
        assert_eq!(
            (paths(&s.files), s.content_type.as_str(), s.truncated),
            (vec!["index"], "text/plain", false)
        );
        assert_eq!(s.files[0].content, b"# Heading\nBody text.\n");

        let s = snapshot(&p, "raw", false, 1 << 20).unwrap();
        assert_eq!(
            (s.content_type.as_str(), s.files[0].content.as_slice()),
            ("text/html", p.html.as_deref().unwrap().as_bytes())
        );

        let s = snapshot(&p, "", true, 1 << 20).unwrap();
        assert_eq!(paths(&s.files), ["index", "raw"]);
        assert_eq!(s.files[1].mime_type, "text/html");

        // Text over the limit is cut and said to be cut; HTML over the limit is refused whole.
        let s = snapshot(
            &Page {
                html: None,
                ..page()
            },
            "page",
            false,
            9,
        )
        .unwrap();
        assert_eq!(
            (s.files[0].content.as_slice(), s.truncated),
            (b"# Headin\n".as_slice(), true)
        );
        // Text that fits with its closing line end is whole.
        let s = snapshot(
            &Page {
                html: None,
                ..page()
            },
            "page",
            false,
            21,
        )
        .unwrap();
        assert_eq!((s.files[0].content.len(), s.truncated), (21, false));
        assert!(snapshot(&p, "raw", false, 10).is_err());
        assert!(snapshot(
            &Page {
                html_truncated: true,
                ..page()
            },
            "page",
            true,
            1 << 20
        )
        .is_err());
    }

    #[test]
    fn a_json_document_is_written_out_in_one_form() {
        let doc = Page {
            mime: "application/json".into(),
            text: "{\"b\":[1,2],\"a\":\"x\"}".into(),
            html: None,
            ..page()
        };
        let s = snapshot(&doc, "json", false, 1 << 20).unwrap();
        assert_eq!(s.content_type, "application/json");
        assert_eq!(
            String::from_utf8(s.files[0].content.clone()).unwrap(),
            "{\n  \"a\": \"x\",\n  \"b\": [\n    1,\n    2\n  ]\n}\n"
        );
        // The same document asked for raw is the text the server sent, under its own type.
        let s = snapshot(&doc, "raw", false, 1 << 20).unwrap();
        assert_eq!(
            (s.content_type.as_str(), s.files[0].content.as_slice()),
            ("application/json", doc.text.as_bytes())
        );
        // A page that is no JSON, asked for as JSON, comes back as its HTML.
        assert_eq!(
            snapshot(&page(), "json", false, 1 << 20)
                .unwrap()
                .content_type,
            "text/html"
        );
    }

    fn json_doc(text: String) -> Page {
        Page {
            final_url: "https://example.org/a".into(),
            status: 200,
            mime: "application/json".into(),
            text,
            ..Page::default()
        }
    }

    #[test]
    fn the_indented_form_of_a_json_document_is_held_to_the_limit() {
        // 60,003 bytes as served; indented, one number to a line, it is two and a half times that.
        let max = 64 << 10;
        let doc = json_doc(format!("[{}1]", "1,".repeat(30_000)));
        assert!(doc.text.len() <= max);
        let s = snapshot(&doc, "json", false, max).unwrap();
        assert_eq!(
            (s.files[0].content.as_slice(), s.content_type.as_str()),
            (doc.text.as_bytes(), "application/json"),
            "a document whose indented form passes the limit is kept as it was served"
        );

        // Nested a hundred deep, the indented form would be a hundred times the document. It is
        // given up at the limit and never built.
        let max = 1 << 20;
        let doc = json_doc(format!(
            "{}{}1{}",
            "[".repeat(100),
            "1,".repeat(500_000),
            "]".repeat(100)
        ));
        assert!(doc.text.len() <= max);
        let s = snapshot(&doc, "json", false, max).unwrap();
        assert!(s.files[0].content.len() <= max);

        // A small document still comes out sorted and indented, and one over the limit as
        // served is refused whole.
        let s = snapshot(&json_doc("{\"b\":1,\"a\":2}".into()), "json", false, 64).unwrap();
        assert_eq!(s.files[0].content, b"{\n  \"a\": 2,\n  \"b\": 1\n}\n");
        assert!(matches!(
            snapshot(
                &json_doc(format!("[{}1]", "1,".repeat(100))),
                "json",
                false,
                64
            ),
            Err(Unfit::TooLarge(_))
        ));
    }

    #[test]
    fn the_json_form_is_made_from_what_the_server_sent() {
        // JSON served under a plain-text type is still the server's own text.
        let mut doc = json_doc("{\"b\":1,\"a\":2}".into());
        doc.mime = "text/plain".into();
        let s = snapshot(&doc, "json", false, 1 << 20).unwrap();
        assert_eq!(s.files[0].content, b"{\n  \"a\": 2,\n  \"b\": 1\n}\n");
        // The text read from a rendered page is not: its spaces were gathered, so it is never
        // parsed. A page asked for as JSON is its rendered HTML.
        let mut p = page();
        p.text = "42".into();
        let s = snapshot(&p, "json", false, 1 << 20).unwrap();
        assert_eq!(
            (s.content_type.as_str(), s.files[0].content.as_slice()),
            ("text/html", p.html.as_deref().unwrap().as_bytes())
        );
    }

    #[test]
    fn rendered_html_that_was_not_collected_is_not_made_up() {
        // The engine's own text was the fallback, so there is no rendered HTML to hand over.
        let mut p = page();
        p.html = None;
        for (shape, keep_raw) in [("raw", false), ("json", false), ("page", true)] {
            assert!(
                matches!(
                    snapshot(&p, shape, keep_raw, 1 << 20),
                    Err(Unfit::NoHtml(_))
                ),
                "{shape} {keep_raw}"
            );
        }
        // The text alone is still the text, and a package says it is not whole.
        assert!(snapshot(&p, "page", false, 1 << 20).is_ok());
        let files = package(&p, "browser", &[], 0, 1 << 20).unwrap();
        let manifest: Value = serde_json::from_slice(&files[0].content).unwrap();
        assert_eq!(manifest["features"]["coverage_status"], "partial");
        assert!(!paths(&files).contains(&"raw.html"));
        // A document the browser shows the source of never had a rendered form.
        let doc = json_doc("{\"a\":1}".into());
        assert!(snapshot(&doc, "raw", true, 1 << 20).is_ok());
        let files = package(&doc, "browser", &[], 0, 1 << 20).unwrap();
        let manifest: Value = serde_json::from_slice(&files[0].content).unwrap();
        assert_eq!(manifest["features"]["coverage_status"], "complete");
    }

    #[test]
    fn a_long_name_is_not_copied_for_every_child() {
        // One node with a name of a megabyte and a thousand children under it. The outline has a
        // line for each, with the name cut once.
        let kids = 1000usize;
        let mut list = vec![json!({
            "nodeId": "0", "role": { "value": "list" }, "name": { "value": "x".repeat(1 << 20) },
            "childIds": (1..=kids).map(|i| i.to_string()).collect::<Vec<_>>()
        })];
        for i in 1..=kids {
            list.push(json!({ "nodeId": i.to_string(), "role": { "value": "listitem" }, "parentId": "0" }));
        }
        let nodes = Value::Array(list);
        // The most memory this process has held, in bytes.
        let peak = || {
            // SAFETY: getrusage fills the structure it is handed.
            let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
            unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
            let unit = if cfg!(target_os = "macos") { 1 } else { 1024 };
            usage.ru_maxrss as usize * unit
        };
        let before = peak();
        let out = outline(&nodes);
        let grew = peak().saturating_sub(before);
        assert_eq!(out.lines().count(), kids + 1);
        assert!(out.len() < 64 << 10, "{} bytes", out.len());
        // A copy per child would be a gibibyte here.
        assert!(grew < 256 << 20, "memory grew by {} MiB", grew >> 20);
    }

    #[test]
    fn links_come_out_once_each_in_a_fixed_order() {
        assert_eq!(
            String::from_utf8(links(&page().links)).unwrap(),
            "https://example.org/about\tAbout\nhttps://example.org/next\tNext page\n"
        );
        assert!(links(&[]).is_empty());
    }

    #[test]
    fn the_outline_keeps_nodes_that_have_a_role_of_their_own() {
        let nodes = json!([
            { "nodeId": "1", "role": { "value": "RootWebArea" }, "name": { "value": "A title" }, "childIds": ["2", "3", "6"] },
            { "nodeId": "2", "role": { "value": "heading" }, "name": { "value": "Heading" }, "parentId": "1",
              "properties": [{ "name": "level", "value": { "value": 2 } }], "childIds": ["4"] },
            { "nodeId": "4", "role": { "value": "StaticText" }, "name": { "value": "Heading" }, "parentId": "2" },
            { "nodeId": "3", "ignored": true, "role": { "value": "generic" }, "parentId": "1", "childIds": ["5"] },
            { "nodeId": "5", "role": { "value": "link" }, "name": { "value": "Next \"page\"" }, "parentId": "3" },
            { "nodeId": "6", "role": { "value": "paragraph" }, "parentId": "1", "childIds": ["7", "1"] },
            { "nodeId": "7", "role": { "value": "StaticText" }, "name": { "value": "Body\n text." }, "parentId": "6" }
        ]);
        assert_eq!(outline(&nodes), "RootWebArea \"A title\"\n  heading[2] \"Heading\"\n  link \"Next \\\"page\\\"\"\n  paragraph\n    StaticText \"Body text.\"\n");
        assert_eq!(outline(&json!(null)), "");
        assert_eq!(outline(&json!([])), "");
    }

    #[test]
    fn a_package_lists_every_file_beside_it_with_its_hash() {
        let mut p = page();
        p.ax_nodes = Some(
            json!([{ "nodeId": "1", "role": { "value": "RootWebArea" }, "name": { "value": "A title" } }]),
        );
        p.data = vec![
            Captured {
                url: "https://example.org/api/z".into(),
                status: 200,
                body: b"{\"z\":1}".to_vec(),
                truncated: false,
            },
            Captured {
                url: "https://example.org/api/a".into(),
                status: 200,
                body: b"{\"a\":1}".to_vec(),
                truncated: false,
            },
            Captured {
                url: "https://example.org/api/a".into(),
                status: 200,
                body: b"{\"a\":1}".to_vec(),
                truncated: false,
            },
        ];
        let files = package(&p, "browser", &[], 3000, 1 << 20).unwrap();
        assert_eq!(
            paths(&files),
            [
                "index",
                "data-01.json",
                "data-02.json",
                "data.json",
                "links.txt",
                "outline.txt",
                "raw.html",
                "text.txt"
            ]
        );
        let manifest: Value = serde_json::from_slice(&files[0].content).unwrap();
        assert_eq!(manifest["schema"], PACKAGE_SCHEMA);
        assert_eq!(
            (
                manifest["capture"].as_str(),
                manifest["representation"].as_str(),
                manifest["driver"].as_str()
            ),
            (Some("package"), Some("rendered_dom"), Some("browser"))
        );
        assert_eq!(
            (
                manifest["http_status"].as_u64(),
                manifest["render_wait_ms"].as_u64()
            ),
            (Some(200), Some(3000))
        );
        assert_eq!(
            manifest["features"],
            json!({ "http_status": 200, "raw_bytes": 46, "coverage_status": "complete", "screenshot_captured": false })
        );
        let listed: Vec<&str> = manifest["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["path"].as_str().unwrap())
            .collect();
        assert_eq!(listed, paths(&files[1..]));
        for (artifact, f) in manifest["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .zip(&files[1..])
        {
            assert_eq!(
                artifact["bytes"].as_u64().unwrap() as usize,
                f.content.len()
            );
            assert_eq!(artifact["sha256"].as_str().unwrap(), sha256_hex(&f.content));
        }
        // The first data file is the one whose address sorts first, whichever arrived first.
        assert_eq!(files[1].content, b"{\"a\":1}");
        let data: Value = serde_json::from_slice(&files[3].content).unwrap();
        assert_eq!(
            data["responses"][1],
            json!({ "path": "data-02.json", "url": "https://example.org/api/z", "status": 200, "bytes": 7, "truncated": false })
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        // Two reads of an unchanged page give the same bytes.
        let again = package(&p, "browser", &[], 3000, 1 << 20).unwrap();
        assert!(files
            .iter()
            .zip(&again)
            .all(|(a, b)| a.content == b.content));
    }

    #[test]
    fn a_package_stays_within_what_the_keeper_reads_back() {
        let mut p = page();
        p.html = None;
        p.text = "x".repeat(100);
        p.data = (0..8)
            .map(|i| Captured {
                url: format!("https://example.org/api/{i}"),
                status: 200,
                body: vec![b'1'; 60],
                truncated: false,
            })
            .collect();
        let files = package(&p, "browser", &[], 0, 100).unwrap();
        let total: usize = files[1..].iter().map(|f| f.content.len()).sum();
        assert!(total <= 400, "{total}");
        let manifest: Value = serde_json::from_slice(&files[0].content).unwrap();
        assert_eq!(manifest["features"]["coverage_status"], "partial");
        assert!(manifest.get("render_wait_ms").is_none());
    }
}
