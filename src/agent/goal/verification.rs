//! A goal check is one foreground verification entry point. This is a
//! conservative eligibility grammar, not a shell sandbox: the normal tool
//! policy is still responsible for approving the exact project command.
fn local_path(word: &str) -> bool {
    !word.starts_with(['/', '\\', '-'])
        && !word.contains(':')
        && !word.split(['/', '\\']).any(|p| p == "..")
}

fn script(word: &str, ext: &[&str]) -> bool {
    local_path(word)
        && word
            .rsplit_once('.')
            .is_some_and(|(base, suffix)| !base.is_empty() && ext.contains(&suffix))
}

fn task(name: &str) -> bool {
    matches!(
        name.split(':').next(),
        Some(
            "test"
                | "check"
                | "verify"
                | "lint"
                | "build"
                | "typecheck"
                | "validate"
                | "coverage"
                | "e2e"
                | "testunit"
                | "integrationtest"
        )
    )
}

pub(super) fn valid_command(command: &str) -> bool {
    // No shell expansion, pipes, redirections, nested interpreters or
    // compound statements whose final exit could conceal an earlier failure.
    if command.is_empty()
        || command
            .chars()
            .any(|c| !c.is_alphanumeric() && !" ._-/\\:=,+".contains(c))
    {
        return false;
    }
    let lower = command.to_ascii_lowercase();
    let args: Vec<_> = lower.split_ascii_whitespace().collect();
    let Some((&first, rest)) = args.split_first() else {
        return false;
    };
    if !local_path(first)
        || rest.iter().any(|a| {
            let arg = a.split('=').next().unwrap_or("");
            matches!(
                arg,
                "--help"
                    | "-h"
                    | "--version"
                    | "--no-run"
                    | "--list"
                    | "--collect-only"
                    | "--dry-run"
                    | "--passwithnotests"
                    | "--skip"
                    | "--exclude"
                    | "-dskiptests"
                    | "-dmaven.test.skip"
                    | "--ignore"
                    | "--ignore-glob"
                    | "--fix"
                    | "--update"
                    | "--update-snapshots"
                    | "-u"
                    | "-c"
                    | "-e"
                    | "/c"
                    | "--exec"
            )
        })
    {
        return false;
    }
    let tool = first
        .strip_prefix("./")
        .or_else(|| first.strip_prefix(".\\"))
        .unwrap_or(first);
    let tool = tool.strip_suffix(".exe").unwrap_or(tool);
    match (tool, rest) {
        ("call", [file]) => script(file, &["cmd", "bat"]),
        ("sh" | "bash", [file]) => script(file, &["sh"]),
        (
            "python" | "python3" | "py",
            ["-m", "pytest" | "unittest" | "compileall" | "ruff" | "mypy", ..],
        ) => true,
        ("python" | "python3" | "py", [file]) => {
            script(file, &["py"])
                && file.rsplit(['/', '\\']).next().is_some_and(|s| {
                    s.starts_with("test") || s.starts_with("verify") || s.starts_with("check")
                })
        }
        ("cargo", ["test" | "check" | "clippy" | "build" | "nextest", ..]) => true,
        ("go", ["test" | "vet" | "build", ..]) => true,
        ("dotnet", ["test" | "build", ..]) => true,
        ("git", ["diff", "--check"]) => true,
        ("npm" | "yarn" | "pnpm" | "bun", ["run", name, ..]) => task(name),
        ("npm" | "yarn" | "pnpm" | "bun" | "deno", [name, ..]) => task(name),
        (
            "make" | "gradle" | "gradlew" | "gradlew.bat" | "mvn" | "mvnw" | "mvnw.cmd",
            [name, ..],
        ) => task(name),
        (
            "pytest" | "py.test" | "ctest" | "phpunit" | "jest" | "vitest" | "mypy" | "eslint"
            | "rspec" | "swiftlint" | "unittest",
            _,
        ) => true,
        ("ruff", ["check", ..]) => true,
        ("swift" | "flutter" | "dart", ["test", ..]) => true,
        (_, []) => script(first, &["cmd", "bat", "sh"]),
        _ => false,
    }
}

/// Explicitly named user checks remain mandatory alongside any additional
/// checks proposed by the model. Never infer a command from ordinary prose.
pub(super) fn required(text: &str) -> impl Iterator<Item = &str> {
    text.split(char::from(96))
        .enumerate()
        .filter_map(|(n, part)| {
            let command = part.trim();
            (n % 2 == 1 && valid_command(command)).then_some(command)
        })
        .chain(
            text.lines()
                .map(str::trim)
                .filter(|line| valid_command(line)),
        )
}

pub(super) fn local_script(command: &str) -> Option<&str> {
    let mut parts = command.split_ascii_whitespace();
    let first = parts.next()?;
    let word = match first.to_ascii_lowercase().as_str() {
        "call" | "bash" | "sh" | "python" | "python3" | "py" => parts.next()?,
        _ => first,
    };
    script(&word.to_ascii_lowercase(), &["cmd", "sh", "bat", "py"]).then_some(word)
}
