//! The Chrome DevTools Protocol as the driver speaks it: JSON messages over a transport, each
//! command with an id, each answer or event read one at a time under a deadline.

use serde_json::{json, Value};
use std::io;
use std::time::Instant;

/// How messages reach the browser and come back. The launched browser is spoken to over a pair
/// of pipes; tests script the other side.
pub trait Transport {
    fn send(&mut self, text: &str) -> io::Result<()>;
    /// The next message, or `None` when `until` passes first. An error means the other side is gone.
    fn recv(&mut self, until: Instant) -> io::Result<Option<String>>;
}

/// One message from the browser.
#[derive(Debug)]
pub enum Incoming {
    Reply {
        id: u64,
        result: Result<Value, String>,
    },
    Event {
        method: String,
        params: Value,
        session: String,
    },
}

pub struct Cdp {
    transport: Box<dyn Transport>,
    next_id: u64,
}

/// The call an unreadable message answers, when it starts the way the engine writes an answer.
fn unreadable_reply(text: &str) -> Option<u64> {
    let digits: String = text
        .strip_prefix("{\"id\":")?
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

/// The message with every `\u` escape that is half of a surrogate pair replaced by the
/// replacement character's escape, or `None` when it holds no such half.
fn whole_characters(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let unit = |at: usize| -> Option<u16> {
        let hex = bytes.get(at + 2..at + 6)?;
        if bytes[at] != b'\\' || bytes[at + 1] != b'u' {
            return None;
        }
        u16::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()
    };
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut mended = false;
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] != b'\\' {
            i += 1;
            continue;
        }
        // A backslash escapes what follows it, so the two are stepped over together.
        let step = match unit(i) {
            Some(0xd800..=0xdbff) if matches!(unit(i + 6), Some(0xdc00..=0xdfff)) => 12,
            Some(0xd800..=0xdfff) => {
                out.push_str(&text[copied..i]);
                out.push_str("\\ufffd");
                copied = i + 6;
                mended = true;
                6
            }
            Some(_) => 6,
            None => 2,
        };
        i += step;
    }
    if !mended {
        return None;
    }
    out.push_str(&text[copied..]);
    Some(out)
}

impl Cdp {
    pub fn new(transport: Box<dyn Transport>) -> Cdp {
        Cdp {
            transport,
            next_id: 0,
        }
    }

    /// Sends a command and returns its id. `session` is empty for a command to the browser itself.
    pub fn send(&mut self, method: &str, params: Value, session: &str) -> Result<u64, String> {
        self.next_id += 1;
        let mut message = json!({ "id": self.next_id, "method": method, "params": params });
        if !session.is_empty() {
            message["sessionId"] = Value::String(session.to_string());
        }
        self.transport
            .send(&message.to_string())
            .map_err(|e| format!("the browser is gone ({e})"))?;
        Ok(self.next_id)
    }

    /// Reads the next message. A message that is not JSON, or has neither an id nor a method, is
    /// passed over.
    pub fn next(&mut self, until: Instant) -> Result<Option<Incoming>, String> {
        loop {
            let Some(text) = self
                .transport
                .recv(until)
                .map_err(|e| format!("the browser is gone ({e})"))?
            else {
                return Ok(None);
            };
            // A page can put half of a character into a string the engine passes on: a title, a
            // dialog's message, a name in the accessibility tree. The engine writes it as an
            // escape that is not text, so the message is read again with those replaced.
            let parsed =
                serde_json::from_str::<Value>(&text).or_else(|first| {
                    match whole_characters(&text) {
                        Some(mended) => serde_json::from_str::<Value>(&mended),
                        None => Err(first),
                    }
                });
            let Ok(mut message) = parsed else {
                // An answer that still cannot be read ends its call: left out, the caller would
                // wait its whole time for it.
                if let Some(id) = unreadable_reply(&text) {
                    return Ok(Some(Incoming::Reply {
                        id,
                        result: Err("the answer could not be read".into()),
                    }));
                }
                continue;
            };
            if let Some(id) = message.get("id").and_then(Value::as_u64) {
                let result = match message.get("error") {
                    Some(err) => Err(err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("error")
                        .to_string()),
                    None => Ok(message
                        .get_mut("result")
                        .map(Value::take)
                        .unwrap_or(Value::Null)),
                };
                return Ok(Some(Incoming::Reply { id, result }));
            }
            if let Some(method) = message
                .get("method")
                .and_then(Value::as_str)
                .map(str::to_string)
            {
                let session = message
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let params = message
                    .get_mut("params")
                    .map(Value::take)
                    .unwrap_or(Value::Null);
                return Ok(Some(Incoming::Event {
                    method,
                    params,
                    session,
                }));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::time::Duration;

    struct Lines(VecDeque<String>);

    impl Transport for Lines {
        fn send(&mut self, _text: &str) -> io::Result<()> {
            Ok(())
        }
        fn recv(&mut self, _until: Instant) -> io::Result<Option<String>> {
            Ok(self.0.pop_front())
        }
    }

    #[test]
    fn half_a_character_in_a_message_is_replaced_and_the_message_read() {
        // As the engine writes a string a page made with half of a surrogate pair in it.
        let lines = [
            r#"{"id":7,"result":{"value":"a\ud83d b\ude00\\ud83d \ud83d\ude00 \"\ud83d"}}"#,
            r#"{"method":"Page.javascriptDialogOpening","params":{"message":"\udc00"},"sessionId":"s"}"#,
        ]
        .map(str::to_string);
        let mut cdp = Cdp::new(Box::new(Lines(VecDeque::from(lines))));
        let until = Instant::now() + Duration::from_secs(1);
        match cdp.next(until) {
            Ok(Some(Incoming::Reply {
                id: 7,
                result: Ok(result),
            })) => assert_eq!(
                result["value"],
                "a\u{fffd} b\u{fffd}\\ud83d \u{1f600} \"\u{fffd}"
            ),
            other => panic!("{other:?}"),
        }
        match cdp.next(until) {
            Ok(Some(Incoming::Event { method, params, .. })) => assert_eq!(
                (method.as_str(), params["message"].as_str()),
                ("Page.javascriptDialogOpening", Some("\u{fffd}"))
            ),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            whole_characters(r#"{"a":"\ud83d\ude00 \\ud83d \u0041"}"#),
            None
        );
    }

    #[test]
    fn an_answer_that_cannot_be_read_ends_its_call() {
        let broken = r#"{"id":7,"result":{"result":{"type":"string","value":"cut off"#;
        let lines = [broken, "noise", r#"{"id":8,"result":{}}"#].map(str::to_string);
        let mut cdp = Cdp::new(Box::new(Lines(VecDeque::from(lines))));
        let until = Instant::now() + Duration::from_secs(1);
        assert!(matches!(
            cdp.next(until),
            Ok(Some(Incoming::Reply {
                id: 7,
                result: Err(_)
            }))
        ));
        // What is no answer at all is passed over, and the next answer is read.
        assert!(matches!(
            cdp.next(until),
            Ok(Some(Incoming::Reply {
                id: 8,
                result: Ok(_)
            }))
        ));
        assert!(matches!(cdp.next(until), Ok(None)));
    }
}
