use std::io::Write;

use super::Screen;

mod diagnostics;
mod images;
pub(super) use diagnostics::diagnose;
pub(super) use images::{paste_image, preview_image, ImagePreview};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Diagnosis {
    pub status: &'static str,
    pub channel: String,
    pub advice: String,
}

type Tool = (&'static str, &'static [&'static str]);
const WINDOWS: &[Tool] = &[("clip", &[])];
const MACOS: &[Tool] = &[("pbcopy", &[])];
const UNIX: &[Tool] = &[
    ("wl-copy", &[]),
    ("xclip", &["-selection", "clipboard"]),
    ("xsel", &["--clipboard", "--input"]),
];

fn local_tools() -> &'static [Tool] {
    if cfg!(windows) {
        WINDOWS
    } else if cfg!(target_os = "macos") {
        MACOS
    } else {
        UNIX
    }
}

fn osc52_only() -> bool {
    std::env::var_os("KAZI_OSC52").as_deref() == Some(std::ffi::OsStr::new("only"))
}

/// Local alias for the shared encoder (OSC 52 clipboard and tests).
fn base64(data: &[u8]) -> String {
    crate::base64::encode(data)
}

/// Ask the terminal itself to set the clipboard with OSC 52. Only used when a
/// remote session makes a local clipboard tool pointless (or `KAZI_OSC52=1`
/// forces it); very large payloads are skipped because terminals cap them.
fn osc52_copy(text: &str) -> bool {
    const CAP: usize = 100_000;
    if text.is_empty() || text.len() > CAP {
        return false;
    }
    let seq = format!("\x1b]52;c;{}\x07", base64(text.as_bytes()));
    let mut out = std::io::stdout();
    out.write_all(seq.as_bytes())
        .and_then(|_| out.flush())
        .is_ok()
}

/// Whether the OSC 52 fallback is worth trying in this environment.
fn osc52_enabled() -> bool {
    std::env::var_os("KAZI_OSC52").is_some()
        || std::env::var_os("SSH_CONNECTION").is_some()
        || std::env::var_os("SSH_TTY").is_some()
}

/// Copy text to the system clipboard, trying the platform's tool first and the
/// terminal's OSC 52 escape as a remote-friendly fallback. Returns how it
/// succeeded, or an error listing what was tried.
pub(super) fn copy_to_clipboard(text: &str) -> Result<String, String> {
    if osc52_only() {
        return osc52_copy(text).then(||"the terminal's OSC 52 clipboard".into())
            .ok_or_else(||"KAZI_OSC52=only requires a terminal clipboard and a nonempty payload of at most 100000 bytes".into());
    }
    use std::process::{Command, Stdio};
    let mut tried = Vec::new();
    for &(cmd, args) in local_tools() {
        tried.push(cmd.to_string());
        let child = Command::new(cmd)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut child) = child else { continue };
        if let Some(stdin) = child.stdin.as_mut() {
            if stdin.write_all(text.as_bytes()).is_err() {
                continue;
            }
        }
        drop(child.stdin.take());
        match child.wait() {
            Ok(status) if status.success() => return Ok(cmd.to_string()),
            _ => continue,
        }
    }
    if osc52_enabled() && osc52_copy(text) {
        return Ok("the terminal's OSC 52 clipboard".to_string());
    }
    Err(format!(
        "no clipboard tool worked (tried: {}). Use the terminal's own selection (Shift+drag), or set KAZI_OSC52=1 to try the terminal clipboard.",
        tried.join(", ")
    ))
}

pub(super) fn copy_entry(screen: &mut Screen, idx: usize) {
    match screen.transcript.entry_text(idx) {
        Some(text) if !text.trim().is_empty() => copy_text(screen, &text),
        _ => screen.flash("Nothing to copy here"),
    }
}

pub(super) fn copy_text(screen: &mut Screen, text: &str) {
    match copy_to_clipboard(&super::theme::clipboard_text(text)) {
        Ok(_) => screen.flash("Copied"),
        Err(error) => screen.flash(format!("Copy failed · {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::{base64, osc52_copy};

    #[test]
    fn base64_encodes_for_the_osc52_clipboard() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"hello"), "aGVsbG8=");
        // nothing to copy is never written to the terminal
        assert!(!osc52_copy(""));
    }
}
