//! A fixed vocabulary of read-only checks. Arguments never become shell code.
use std::time::Duration;

use super::{Source, Spec};

pub(super) const USAGE: &str = "/loop 5m ci [--count 12] [--for 1h]\n\
/loop 1s status PATH\n\
/watch [log] PATH [--match ERROR]\n\
/watch file PATH  ·  /watch job ID\n\
Watch options: --every 5s --count 3600 --for 1h\n\
Quote paths with spaces. Use /jobs checks [ID] to manage checks.";

pub(super) enum Request {
    List(Option<u64>),
    Start(Spec),
}

pub(super) fn request(verb: &str, args: &str) -> Result<Request, String> {
    let verb = verb.trim_start_matches('/');
    let mut words = words(args)?;
    if matches!(verb, "jobs" | "checks") {
        if words.first() == Some(&"checks") {
            words.remove(0);
        }
        return match words.as_slice() {
            [] => Ok(Request::List(None)),
            [id] => Ok(Request::List(Some(number(
                id.trim_start_matches('#'),
                "Check ID",
            )?))),
            _ => Err("Use /jobs checks [ID]".into()),
        };
    }
    if words.is_empty() {
        return Ok(Request::List(None));
    }
    let mut interval = None;
    let mut limit = None;
    let mut lifetime = None;
    let mut pattern = None;
    let mut args = Vec::new();
    let mut iter = words.into_iter();
    while let Some(word) = iter.next() {
        if !word.starts_with("--") {
            args.push(word);
            continue;
        }
        let value = iter
            .next()
            .filter(|v| !v.starts_with("--"))
            .ok_or_else(|| format!("Missing value for {word}"))?;
        match word {
            "--every" if verb == "watch" && interval.is_none() => interval = Some(duration(value)?),
            "--count" if limit.is_none() => {
                let n = number(value, "Count")?;
                if n > 86_400 {
                    return Err("Count cannot exceed 86400".into());
                }
                limit = Some(n);
            }
            "--for" if lifetime.is_none() => lifetime = Some(duration(value)?),
            "--match" if verb == "watch" && pattern.is_none() => pattern = Some(value),
            _ => return Err(format!("Unsupported or repeated option: {word}")),
        }
    }
    let source = match verb {
        "loop" => {
            let [every, rest @ ..] = args.as_slice() else {
                return Err("Expected an interval and a check".into());
            };
            interval = Some(duration(every)?);
            match rest {
                ["ci" | "检查当前分支的 CI，结束后通知我并停止"]
                | ["检查当前分支的", "CI，结束后通知我并停止"] => Source::Ci,
                ["status", path] => Source::Status((*path).into()),
                _ => {
                    return Err(
                        "Choose ci or status PATH. Shell commands are not supported.".into(),
                    )
                }
            }
        }
        "watch" => match args.as_slice() {
            ["file", path] => Source::File((*path).into()),
            ["job", id] => Source::Job(number(id.trim_start_matches('#'), "Job ID")?),
            ["file" | "job" | "log"] => return Err("Missing watch target".into()),
            [path] | ["log", path] | [path, "出现新的错误时通知我"] => {
                Source::Log((*path).into(), pattern.take().unwrap_or("error").into())
            }
            _ => return Err("Choose log PATH, file PATH or job ID".into()),
        },
        _ => return Err("Unknown check".into()),
    };
    if pattern.is_some() {
        return Err("--match only applies to logs".into());
    }
    Ok(Request::Start(Spec {
        source,
        interval: interval.unwrap_or(Duration::from_secs(5)),
        limit: limit.unwrap_or(3600),
        lifetime: lifetime.unwrap_or(Duration::from_secs(3600)),
    }))
}

// Split quoted values without treating Windows path separators as escapes.
fn words(mut text: &str) -> Result<Vec<&str>, String> {
    if text.chars().any(|c| c.is_control() && c != '\t') {
        return Err("Enter one check per line".into());
    }
    let mut result = Vec::new();
    loop {
        text = text.trim_start();
        let Some(c) = text.chars().next() else {
            return Ok(result);
        };
        let value;
        if matches!(c, '"' | '\'') {
            (value, text) = text[1..].split_once(c).ok_or("Unclosed quote")?;
            if !text.is_empty() && !text.starts_with(char::is_whitespace) {
                return Err("Add a space after the closing quote".into());
            }
        } else {
            (value, text) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        }
        if value.trim().is_empty() {
            return Err("Empty argument".into());
        }
        result.push(value);
    }
}

fn number(value: &str, label: &str) -> Result<u64, String> {
    value
        .parse::<u64>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| format!("{label} must be a positive integer"))
}

fn duration(text: &str) -> Result<Duration, String> {
    let units = [('s', 1), ('m', 60), ('h', 3600)];
    units
        .into_iter()
        .find_map(|(unit, scale)| {
            text.strip_suffix(unit)?
                .parse::<u64>()
                .ok()?
                .checked_mul(scale)
        })
        .filter(|n| (1..=86_400).contains(n))
        .map(Duration::from_secs)
        .ok_or_else(|| "Use a duration from 1s to 24h, such as 5m".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn start(verb: &str, args: &str) -> Spec {
        let Request::Start(spec) = request(verb, args).unwrap() else {
            panic!()
        };
        spec
    }

    #[test]
    fn examples_and_quoted_values() {
        let ci = start("/loop", "5m 检查当前分支的 CI，结束后通知我并停止");
        assert!(matches!(ci.source, Source::Ci));
        assert_eq!(ci.interval.as_secs(), 300);
        let log = start("watch", "logs/server.log 出现新的错误时通知我");
        assert!(
            matches!(log.source, Source::Log(p, m) if p == Path::new("logs/server.log") && m == "error")
        );
        let log = start(
            "watch",
            r#"log "D:\项目 A\app.log" --match 'new error' --every 1s --count 4 --for 24h"#,
        );
        assert!(
            matches!(log.source, Source::Log(p, m) if p == Path::new(r"D:\项目 A\app.log") && m == "new error")
        );
        assert_eq!(
            (log.interval.as_secs(), log.limit, log.lifetime.as_secs()),
            (1, 4, 86400)
        );
        assert!(matches!(
            start("loop", "1s status 'ci file'").source,
            Source::Status(_)
        ));
        assert!(matches!(
            start("watch", "file file.txt").source,
            Source::File(_)
        ));
        assert!(matches!(start("watch", "job 15").source, Source::Job(15)));
        assert!(matches!(
            request("jobs", "checks 15"),
            Ok(Request::List(Some(15)))
        ));
    }

    #[test]
    fn never_fall_back_to_another_source_or_widen_an_invalid_limit() {
        for args in [
            "0s ci",
            "5m echo unsafe",
            "5m ci --every 1s",
            "1s ci --for 25h",
            "1s ci --for 18446744073709551615h",
            "5m ci --count 0",
            "5m ci --count 99999",
            "5m ci --count 2 --count 3",
            "1s ci\n/loop 1s ci",
            "1s ci --for",
        ] {
            assert!(request("loop", args).is_err(), "{args}");
        }
        for args in [
            "file",
            "job 0",
            "job bad",
            "file x --match oops",
            "x --match ''",
            "'open",
            "x --for",
            "x --unknown a",
        ] {
            assert!(request("watch", args).is_err(), "{args}");
        }
    }
}
