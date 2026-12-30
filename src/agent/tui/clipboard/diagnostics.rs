//! Passive checks only. Never invoke a helper or issue a terminal query.
//! Report labels come from the built-in channel list, never the environment.
use std::io::IsTerminal;
use std::path::Path;

use super::{Diagnosis, Tool};

const TEST: &str = "Copy KAZI-CLIP-TEST outside Kazi, then paste it into Input test.";
const SELECT: &str = "Try Shift+drag and the terminal's Copy action.";

#[derive(Default)]
struct Conditions {
    only: bool,
    fallback: bool,
    basic: bool,
    terminal: bool,
    wayland: bool,
    x11: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Found {
    Yes,
    Missing,
    #[cfg(any(unix, test))]
    NotExecutable,
    Unknown,
}

fn executable(path: &Path) -> Found {
    let meta = match path.metadata() {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Found::Missing,
        Err(_) => return Found::Unknown,
    };
    if !meta.is_file() {
        return Found::Missing;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return Found::NotExecutable;
        }
    }
    Found::Yes
}

fn lookup(name: &str) -> Found {
    let Some(path) = std::env::var_os("PATH") else {
        return Found::Unknown;
    };
    let file = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_owned()
    };
    let mut result = Found::Missing;
    for dir in std::env::split_paths(&path).filter(|p| !p.as_os_str().is_empty()) {
        match executable(&dir.join(&file)) {
            Found::Yes => return Found::Yes,
            Found::Missing => {}
            state => result = state,
        }
    }
    result
}

pub(in crate::agent::tui) fn diagnose() -> Diagnosis {
    let set = |name| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    let conditions = Conditions {
        only: super::osc52_only(),
        fallback: super::osc52_enabled(),
        basic: std::env::var("TERM").is_ok_and(|v| v.eq_ignore_ascii_case("dumb")),
        terminal: std::io::stdout().is_terminal(),
        wayland: set("WAYLAND_DISPLAY") || set("WAYLAND_SOCKET"),
        x11: set("DISPLAY"),
    };
    assess(super::local_tools(), conditions, lookup)
}

fn assess(candidates: &[Tool], env: Conditions, find: impl Fn(&str) -> Found) -> Diagnosis {
    let mut ready = Vec::new();
    let mut unavailable = Vec::new();
    let mut uncertain = false;
    if !env.only {
        for &(tool, _) in candidates {
            let why = match find(tool) {
                Found::Yes if tool == "wl-copy" && !env.wayland => "no Wayland display advertised",
                Found::Yes if matches!(tool, "xclip" | "xsel") && !env.x11 => {
                    "no X11 display advertised"
                }
                Found::Yes => {
                    ready.push(tool);
                    continue;
                }
                Found::Missing => "not found on PATH",
                #[cfg(any(unix, test))]
                Found::NotExecutable => "not executable",
                Found::Unknown => {
                    uncertain = true;
                    "lookup unavailable"
                }
            };
            unavailable.push(format!("{tool} {why}"));
        }
    }
    if !ready.is_empty() {
        if env.fallback {
            ready.push("OSC 52 fallback");
        }
        return Diagnosis {
            status: "Manual",
            channel: ready.join(" / "),
            advice: TEST.into(),
        };
    }
    if env.only || env.fallback {
        let channel = if env.only {
            "OSC 52 only".to_string()
        } else {
            format!("OSC 52 fallback · {}", unavailable.join(", "))
        };
        let (status, advice) = if env.basic {
            (
                "Limited",
                format!("A basic terminal may ignore OSC 52. {SELECT} {TEST}"),
            )
        } else if !env.terminal {
            (
                "Unknown",
                format!("Terminal output not detected. {SELECT} {TEST}"),
            )
        } else {
            ("Manual", format!("Terminal must allow OSC 52. {TEST}"))
        };
        return Diagnosis {
            status,
            channel,
            advice,
        };
    }
    Diagnosis {
        status: if uncertain { "Unknown" } else { "Limited" },
        channel: unavailable.join(", "),
        advice: format!("{SELECT} {TEST}"),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{MACOS, UNIX, WINDOWS};
    use super::*;

    #[test]
    fn forced_basic_terminal_skips_local_helpers_and_has_a_manual_route() {
        let d = assess(
            WINDOWS,
            Conditions {
                only: true,
                basic: true,
                terminal: true,
                ..Default::default()
            },
            |_| panic!("local lookup must be bypassed"),
        );
        assert_eq!(d.status, "Limited");
        assert_eq!(d.channel, "OSC 52 only");
        for expected in ["may ignore", "Shift+drag", "KAZI-CLIP-TEST", "Input test"] {
            assert!(d.advice.contains(expected), "{d:?}");
        }
    }

    #[test]
    fn presence_is_not_proof_of_a_successful_transfer() {
        for candidates in [WINDOWS, MACOS] {
            let d = assess(candidates, Conditions::default(), |_| Found::Yes);
            assert_eq!(d.status, "Manual");
            assert_eq!(d.channel, candidates[0].0);
            assert!(d.advice.contains("outside Kazi"));
        }
        let d = assess(
            UNIX,
            Conditions {
                terminal: true,
                x11: true,
                fallback: true,
                ..Default::default()
            },
            |_| Found::Yes,
        );
        assert_eq!(d.channel, "xclip / xsel / OSC 52 fallback");
        let d = assess(
            UNIX,
            Conditions {
                wayland: true,
                ..Default::default()
            },
            |_| Found::Yes,
        );
        assert_eq!(d.channel, "wl-copy");
    }

    #[test]
    fn no_display_missing_helpers_and_uncertain_lookups_have_distinct_reasons() {
        let d = assess(UNIX, Conditions::default(), |tool| match tool {
            "wl-copy" | "xclip" => Found::Yes,
            _ => Found::NotExecutable,
        });
        assert_eq!(d.status, "Limited");
        assert!(
            d.channel.contains("Wayland")
                && d.channel.contains("X11")
                && d.channel.contains("not executable")
        );
        let d = assess(WINDOWS, Conditions::default(), |_| Found::Missing);
        assert_eq!(d.status, "Limited");
        assert_eq!(d.channel, "clip not found on PATH");
        let d = assess(MACOS, Conditions::default(), |_| Found::Unknown);
        assert_eq!(d.status, "Unknown");
        assert_eq!(d.channel, "pbcopy lookup unavailable");
    }

    #[test]
    fn fallback_requires_manual_confirmation_and_never_echoes_probe_input() {
        let hidden = "private-path-with-secret-token";
        let d = assess(
            WINDOWS,
            Conditions {
                fallback: true,
                terminal: true,
                ..Default::default()
            },
            |name| executable(&Path::new(hidden).join(name)),
        );
        assert_eq!(d.status, "Manual");
        assert!(d.channel.contains("OSC 52 fallback"));
        assert!(!format!("{d:?}").contains(hidden));
        let d = assess(
            MACOS,
            Conditions {
                only: true,
                ..Default::default()
            },
            |_| unreachable!(),
        );
        assert_eq!(d.status, "Unknown");
        assert!(d.advice.contains("Terminal output not detected"));
    }
}
