//! Log line handling: cleaning, cutting, tail buffers and streaming line split.

use std::{collections::VecDeque, sync::LazyLock};

use regex::Regex;

use crate::CoreError;

/// A single log line longer than this is cut.
const MAX_LINE_BYTES: usize = 1 << 20;

static CONSOLE_NOTE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("\x1b\\[8mha:[^\x1b]*\x1b\\[0m").unwrap());
static ANSI: LazyLock<Regex> = LazyLock::new(|| Regex::new("\x1b\\[[0-9;?]*[ -/]*[@-~]").unwrap());
static TIMESTAMP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\[\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z\] ").unwrap());

/// Console notes are always removed; ANSI codes and Timestamper prefixes unless raw.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Cleaner {
    pub raw: bool,
}

impl Cleaner {
    pub fn line(self, l: &str) -> String {
        if l.is_empty() {
            return String::new();
        }
        let l = CONSOLE_NOTE.replace_all(l, "");
        if self.raw {
            return l.into_owned();
        }
        let l = ANSI.replace_all(&l, "");
        TIMESTAMP.replace(&l, "").into_owned()
    }

    pub fn stripped(self) -> Vec<String> {
        if self.raw {
            vec![]
        } else {
            vec!["ansi".into(), "timestamps".into()]
        }
    }
}

/// Cuts to at most `max` chars, marking the cut with "...". No trimming.
pub(crate) fn cut_line(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}...", &s[..i]),
        None => s.to_owned(),
    }
}

/// Trims, then cuts to `max` chars.
pub(crate) fn trim_text(s: &str, max: usize) -> String {
    cut_line(s.trim(), max)
}

/// First line, trimmed and cut to 500 chars.
pub(crate) fn first_line(s: &str) -> String {
    trim_text(s.trim().lines().next().unwrap_or(""), 500)
}

/// Keeps the last `n` lines added and counts all of them.
#[derive(Debug)]
pub(crate) struct Tail {
    buf: VecDeque<String>,
    n: usize,
    pub total: usize,
}

impl Tail {
    pub fn new(n: usize) -> Self {
        Self {
            buf: VecDeque::with_capacity(n.min(4096)),
            n,
            total: 0,
        }
    }
    pub fn add(&mut self, s: String) {
        self.total += 1;
        if self.n == 0 {
            return;
        }
        if self.buf.len() == self.n {
            self.buf.pop_front();
        }
        self.buf.push_back(s);
    }
    pub fn lines(&self) -> Vec<String> {
        self.buf.iter().cloned().collect()
    }
    pub fn into_lines(self) -> Vec<String> {
        self.buf.into()
    }
}

/// Calls `f` for every line of the body, without "\n" or "\r\n". A final
/// fragment without newline is a line too. `f` returning false stops reading.
pub(crate) async fn each_line(
    mut resp: reqwest::Response,
    mut f: impl FnMut(String) -> bool,
) -> Result<(), CoreError> {
    let mut buf: Vec<u8> = Vec::new();
    let push = |buf: &mut Vec<u8>, part: &[u8]| {
        let room = MAX_LINE_BYTES.saturating_sub(buf.len());
        buf.extend_from_slice(&part[..part.len().min(room)]);
    };
    let emit = |buf: &mut Vec<u8>| {
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
        let s = String::from_utf8_lossy(buf).into_owned();
        buf.clear();
        s
    };
    while let Some(chunk) = resp.chunk().await.map_err(read_err)? {
        let mut rest = &chunk[..];
        while let Some(i) = rest.iter().position(|&b| b == b'\n') {
            push(&mut buf, &rest[..i]);
            if !f(emit(&mut buf)) {
                return Ok(());
            }
            rest = &rest[i + 1..];
        }
        push(&mut buf, rest);
    }
    if !buf.is_empty() {
        f(emit(&mut buf));
    }
    Ok(())
}

fn read_err(e: reqwest::Error) -> CoreError {
    CoreError::upstream(format!("reading build log failed: {e}")).retryable(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleaning() {
        let c = Cleaner { raw: false };
        let l = "[2024-01-02T03:04:05.123Z] \x1b[31mERROR\x1b[0m boom\x1b[8mha:abc\x1b[0m";
        assert_eq!(c.line(l), "ERROR boom");
        let raw = Cleaner { raw: true }.line(l);
        assert!(raw.contains("\x1b[31m") && !raw.contains("ha:abc"));
    }

    #[test]
    fn tail_and_cut() {
        let mut t = Tail::new(2);
        for s in ["a", "b", "c"] {
            t.add(s.into());
        }
        assert_eq!(t.lines(), ["b", "c"]);
        assert_eq!(t.total, 3);
        assert_eq!(cut_line("héllo", 2), "hé...");
        assert_eq!(cut_line("hi", 2), "hi");
        assert_eq!(first_line("  one\ntwo"), "one");
    }
}
