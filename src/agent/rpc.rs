// SPDX-License-Identifier: MIT OR Apache-2.0

//! JSON-RPC 2.0, one message per line, as ACP sends it over stdio.

use std::io::{BufRead, Read};

use serde_json::{json, Value};

/// The longest line read. A tool result carries its images as base64, so a
/// line can be several MB.
pub const MAX_LINE: u64 = 64 << 20;

#[derive(Debug, PartialEq)]
pub enum Incoming {
    Request {
        id: Value,
        method: String,
    },
    Notification {
        method: String,
        params: Value,
    },
    Response {
        id: u64,
        result: Result<Value, String>,
    },
}

/// The next message, or `None` at the end of the stream. Blank lines, and
/// lines that are not JSON objects (a stray log line), are skipped.
pub fn read(reader: &mut impl BufRead, max: u64) -> Result<Option<Incoming>, String> {
    loop {
        let mut line = Vec::new();
        let read = reader
            .take(max.saturating_add(1))
            .read_until(b'\n', &mut line)
            .map_err(|e| e.to_string())?;
        if read == 0 {
            return Ok(None);
        }
        if line.last() != Some(&b'\n') && line.len() as u64 > max {
            return Err(format!("a message longer than {max} bytes"));
        }
        if line.trim_ascii_start().first() != Some(&b'{') {
            continue;
        }
        let message =
            serde_json::from_slice(&line).map_err(|e| format!("a broken message: {e}"))?;
        return parse(message).map(Some);
    }
}

fn parse(mut message: Value) -> Result<Incoming, String> {
    let id = message
        .get_mut("id")
        .map(Value::take)
        .filter(|id| !id.is_null());
    let method = message
        .get("method")
        .and_then(Value::as_str)
        .map(str::to_string);
    match (id, method) {
        (Some(id), Some(method)) => Ok(Incoming::Request { id, method }),
        (None, Some(method)) => Ok(Incoming::Notification {
            method,
            params: message
                .get_mut("params")
                .map(Value::take)
                .unwrap_or_default(),
        }),
        (Some(id), None) => {
            let id = id.as_u64().ok_or("a reply to a request nobody sent")?;
            let result = match message.get("error").filter(|e| !e.is_null()) {
                Some(error) => Err(error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error")
                    .to_string()),
                None => Ok(message
                    .get_mut("result")
                    .map(Value::take)
                    .unwrap_or_default()),
            };
            Ok(Incoming::Response { id, result })
        }
        (None, None) => Err("a message with no method and no id".into()),
    }
}

pub fn request(id: u64, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

pub fn notification(method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "method": method, "params": params })
}

pub fn reply(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

pub fn no_such_method(id: Value, method: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": -32601, "message": format!("no method {method}") },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_all(text: &str, max: u64) -> Result<Vec<Incoming>, String> {
        let mut reader = text.as_bytes();
        let mut all = Vec::new();
        while let Some(message) = read(&mut reader, max)? {
            all.push(message);
        }
        Ok(all)
    }

    #[test]
    fn a_log_line_between_messages_is_skipped() {
        let text = "starting…\n\n{\"id\":3,\"result\":{\"a\":1}}\n{\"id\":4,\"error\":{\"message\":\"no\"}}\n";
        assert_eq!(
            read_all(text, MAX_LINE).unwrap(),
            [
                Incoming::Response {
                    id: 3,
                    result: Ok(json!({"a": 1}))
                },
                Incoming::Response {
                    id: 4,
                    result: Err("no".into())
                },
            ]
        );
    }

    #[test]
    fn broken_and_oversized_lines_are_errors() {
        assert!(read_all("{\"id\":", MAX_LINE).is_err());
        assert!(read_all("{}\n", MAX_LINE).is_err());
        assert!(read_all("{\"id\":\"x\",\"result\":1}\n", MAX_LINE).is_err());
        let long = format!("{{\"method\":\"{}\"}}\n", "x".repeat(100));
        assert!(read_all(&long, 50).unwrap_err().contains("50 bytes"));
        assert!(read_all(&long, 200).is_ok());
    }
}
