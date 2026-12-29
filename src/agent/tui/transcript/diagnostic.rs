//! Select evidence from the retained streams. Never infer execution status from text.
use std::collections::VecDeque;
use std::sync::LazyLock;

use regex_automata::meta::Regex;
use unicode_width::UnicodeWidthStr;

use super::super::theme::sanitize_terminal;
use crate::llm::CommandRecord;

static ERROR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?ix)
      ^\s*(?:\[[^\]]{1,32}\]\s*)?(?:fail(?:ed|ure)?\b|fatal\b|panic(?:ked)?\b|error\b|exception\b|assert(?:ion)?\b|expected\b|received\b|left:|right:|E\s+assert)
      | \b(?:\w+(?:Error|Exception)|error\[[A-Z]\d+\]|errno\s+\d+|(?-i:E(?:NOENT|ACCES|PERM|INVAL|EXIST|CONNREFUSED|ADDRINUSE|PIPE|IO|TIMEDOUT)))\b
      | \b(?:panicked\s+at|permission\s+denied|command\s+not\s+found|no\s+such\s+file|cannot\s+find|undefined\s+reference)\b
      | \bexpected\b.*\b(?:got|actual|received)\b
      | (?:错误[:：]|断言失败|预期.+实际)
    ").expect("diagnostic pattern")
});
static LOCATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(?:[^\s:]+\.[a-z0-9_]{1,12}[:(]\d+|File\s+"[^"]+",\s+line\s+\d+)"#)
        .expect("file location")
});
static TOTAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)(?:\b\d+\s+(?:passed|failed|errors?|skipped|tests?)\b|^test result:|^tests?:\s+\d|^={2,}.*failed|\d+\s*(?:通过|失败))"
).expect("test statistics")
});

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Error,
    Location,
    Total,
    Other,
}

fn kind(line: &str) -> Kind {
    if TOTAL.is_match(line) && !LOCATION.is_match(line) {
        Kind::Total
    } else if ERROR.is_match(line) {
        Kind::Error
    } else if LOCATION.is_match(line) {
        Kind::Location
    } else {
        Kind::Other
    }
}

pub(in crate::agent::tui) fn is_error_diagnostic(text: &str) -> bool {
    kind(sanitize_terminal(text).trim()) == Kind::Error
}

fn visible(line: &str) -> Option<(&str, String)> {
    line.rsplit('\r').find_map(|raw| {
        let text = sanitize_terminal(raw);
        (!text.trim().is_empty()).then_some((raw, text))
    })
}

/// A reference into the original pipe, so the reader can locate even repeated lines.
pub(in crate::agent::tui) fn first_diagnostic(record: &CommandRecord) -> Option<&str> {
    if !record.code.is_some_and(|code| code != 0) {
        return None;
    }
    let mut location = None;
    for (raw, text) in record
        .stdout
        .lines()
        .chain(record.stderr.lines())
        .filter_map(visible)
    {
        match kind(text.trim()) {
            Kind::Error => return Some(raw),
            Kind::Location if location.is_none() => location = Some(raw),
            _ => {}
        }
    }
    location
}

struct Sample {
    index: usize,
    text: String,
    stderr: bool,
    kind: Kind,
}

pub(super) struct Row {
    pub text: String,
    pub stderr: bool,
    pub diagnostic: bool,
}

/// Keep a bounded candidate set even when the first useful line is thousands
/// of lines before the tail. Resolve priorities before sorting in stream order.
pub(super) fn excerpt(stdout: &str, stderr: &str, limit: usize, width: usize) -> (Vec<Row>, usize) {
    let mut errors = Vec::new();
    let mut locations = Vec::new();
    let mut total = None;
    let mut tails = [VecDeque::new(), VecDeque::new()];
    let mut count = 0;
    for (pipe, stream) in [stdout, stderr].into_iter().enumerate() {
        for (_, text) in stream.lines().filter_map(visible) {
            let item = Sample {
                index: count,
                kind: kind(text.trim()),
                text,
                stderr: pipe == 1,
            };
            count += 1;
            match item.kind {
                Kind::Error | Kind::Location => {
                    let bucket = if item.kind == Kind::Error {
                        &mut errors
                    } else {
                        &mut locations
                    };
                    if bucket.len() < limit
                        && !bucket
                            .iter()
                            .any(|e: &Sample| e.text.trim() == item.text.trim())
                    {
                        bucket.push(item);
                    }
                }
                Kind::Total => total = Some(item),
                _ => {
                    if tails[pipe].len() >= limit {
                        tails[pipe].pop_front();
                    }
                    tails[pipe].push_back(item);
                }
            }
        }
    }
    let mut selected = Vec::new();
    let mut slots = limit;
    let mut candidates = errors
        .iter()
        .take(1)
        .chain(total.iter())
        .chain(locations.iter().take(1))
        .chain(errors.iter().skip(1))
        .chain(locations.iter().skip(1))
        .chain(tails[1].iter().rev().take(3))
        .chain(tails[0].iter().rev())
        .chain(tails[1].iter().rev().skip(3));
    while slots > 0 {
        let Some(item) = candidates.next() else { break };
        let diagnostic = matches!(item.kind, Kind::Error | Kind::Location);
        let n = if diagnostic
            && slots >= 3
            && item.text.width() > width
            && item.text.width() <= 2 * width
        {
            2
        } else {
            1
        };
        selected.push((item, n));
        slots -= n;
    }
    selected.sort_by_key(|(s, _)| s.index);
    let omitted = count - selected.len();
    let mut rows = Vec::new();
    for (item, n) in selected {
        let mut add = |text: &str| {
            rows.push(Row {
                text: text.to_owned(),
                stderr: item.stderr,
                diagnostic: matches!(item.kind, Kind::Error | Kind::Location),
            })
        };
        if n == 1 {
            add(&item.text);
        } else {
            for part in crate::agent::tui::split_rows(&item.text, width.max(1), true).take(n) {
                add(part);
            }
        }
    }
    (rows, omitted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_the_assertion_and_statistics_in_original_order_without_changing_raw_output() {
        let assertion = "FAILED api.py:2 expected 30, got 15";
        for before in [0, 7, 16] {
            let stdout = format!(
                "starting tests\n{}{assertion}\n{assertion}\n{}16 passed, 1 failed",
                "PASS case\n".repeat(before),
                "PASS case\n".repeat(16 - before)
            );
            let record = CommandRecord {
                stdout: stdout.clone(),
                code: Some(1),
                ..Default::default()
            };
            let (rows, omitted) = excerpt(&stdout, "", 5, 68);
            assert_eq!(omitted, 15);
            assert_eq!(rows.last().unwrap().text, "16 passed, 1 failed");
            assert_eq!(
                rows.iter()
                    .filter(|row| row.text == assertion && row.diagnostic)
                    .count(),
                1
            );
            assert_eq!(first_diagnostic(&record), Some(assertion));
            assert_eq!(record.output(), stdout);
        }
    }

    #[test]
    fn diagnostics_in_late_stderr_survive_many_locations_and_preserve_stream_identity() {
        let record = CommandRecord {
            stdout: format!(
                "{}16 passed, 1 failed",
                (1..=25)
                    .map(|n| format!("config.py:{n}\n"))
                    .collect::<String>()
            ),
            stderr: format!(
                "\x1b[0;31mAssertionError: expected 30, got 15\x1b[0m\n{}",
                "trace\n".repeat(99)
            ),
            code: Some(1),
            ..Default::default()
        };
        let (rows, _) = excerpt(&record.stdout, &record.stderr, 5, 68);
        assert!(rows
            .iter()
            .any(|r| r.text.contains("AssertionError") && r.stderr && r.diagnostic));
        assert!(rows
            .iter()
            .any(|r| r.text.ends_with("1 failed") && !r.stderr));
        assert_eq!(first_diagnostic(&record), record.stderr.lines().next());
        assert!(!is_error_diagnostic("foo.txt:7"));
        assert!(is_error_diagnostic("error[E0317]: missing else"));
    }

    #[test]
    fn ordinary_nonzero_exit_is_not_a_diagnosis() {
        for text in [
            "",
            "0 results",
            "probe returned 1",
            "0 errors",
            "example file",
        ] {
            let record = CommandRecord {
                stdout: text.to_string(),
                code: Some(1),
                ..Default::default()
            };
            assert_eq!(first_diagnostic(&record), None);
        }
        let record = CommandRecord {
            stdout: "FAILED in a fixture".into(),
            code: Some(0),
            ..Default::default()
        };
        assert_eq!(first_diagnostic(&record), None);
    }
}
