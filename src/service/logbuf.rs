//! In-memory ring buffer of sing-box log lines, exposed via /api/logs.

use std::collections::VecDeque;
use std::sync::Mutex;

use lazy_static::lazy_static;

const MAX_LINES: usize = 500;

lazy_static! {
    static ref LOG_BUFFER: Mutex<VecDeque<String>> = Mutex::new(VecDeque::with_capacity(MAX_LINES));
}

/// Append a sing-box log line
pub fn push_line(line: &str) {
    let mut buf = LOG_BUFFER.lock().unwrap();
    if buf.len() >= MAX_LINES {
        buf.pop_front();
    }
    buf.push_back(line.to_string());
}

/// Dump all buffered lines (oldest first)
pub fn dump() -> String {
    let buf = LOG_BUFFER.lock().unwrap();
    let mut out = String::new();
    for line in buf.iter() {
        out.push_str(line);
        out.push('\n');
    }
    out
}
