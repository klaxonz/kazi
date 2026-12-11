/// The path behind one raw `@token`, with trailing punctuation stripped.
fn ref_path(raw: &str) -> Option<&str> {
    let path = raw.strip_prefix('@')?;
    let path = path.trim_end_matches([',', '.', ';', ':', ')', ']', '"', '\'']);
    (!path.is_empty()).then_some(path)
}

/// The `@path` references a task mentions, deduped and in order. The TUI shows
/// this before the task runs so an attachment is never invisible.
pub fn file_ref_names(task: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in task.split_whitespace() {
        if let Some(path) = ref_path(raw) {
            if !out.iter().any(|p| p == path) {
                out.push(path.to_string());
            }
        }
    }
    out
}

/// Expand `@path` references in a task into attached file contents (capped at
/// 64 KiB per file, binaries skipped, missing files reported inline). The
/// model sees the augmented text; the transcript still shows what the user
/// typed.
pub fn expand_file_refs(task: &str, cwd: &std::path::Path) -> String {
    const CAP: usize = 64 * 1024;
    let mut attachments: Vec<String> = Vec::new();
    for raw in task.split_whitespace() {
        let Some(path) = ref_path(raw) else {
            continue;
        };
        if image_media_type(path).is_some() {
            // images travel as message parts, not as text (see
            // `expand_image_refs`); one line keeps the transcript honest
            attachments.push(format!("[image attached @{path}: sent as an image part]"));
            continue;
        }
        let full = cwd.join(path);
        match std::fs::read(&full) {
            Ok(bytes) if bytes.iter().take(8192).any(|b| *b == 0) => {
                attachments.push(format!("[attached @{path}: binary, skipped]"));
            }
            Ok(bytes) => {
                let truncated = bytes.len() > CAP;
                let text = String::from_utf8_lossy(&bytes[..bytes.len().min(CAP)]);
                attachments.push(format!(
                    "[attached @{path}: {} bytes{}]\n{text}",
                    bytes.len(),
                    if truncated { ", truncated" } else { "" }
                ));
            }
            Err(_) => attachments.push(format!("[cannot attach @{path}: not readable]")),
        }
    }
    if attachments.is_empty() {
        task.to_string()
    } else {
        format!("{task}\n\n{}", attachments.join("\n\n"))
    }
}

/// Media type for an image path we can attach, or `None` for anything else.
/// Extensions are only a hint: the bytes are what the wire sends, and this
/// list is the set both provider wires accept.
pub fn image_media_type(path: &str) -> Option<&'static str> {
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())?
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        _ => None,
    }
}

/// Largest image sent to a provider (base64 makes it ~33% bigger on the wire).
const MAX_IMAGE_BYTES: u64 = 5 * 1024 * 1024;

/// Collect the image `@paths` in a task as message parts.
///
/// Returns `(images, notes)`: `notes` are one-line, human-facing explanations
/// for anything that could not be attached (missing, too large, empty), so the
/// user learns about it instead of silently losing the attachment.
pub fn expand_image_refs(
    task: &str,
    cwd: &std::path::Path,
) -> (Vec<crate::llm::ImagePart>, Vec<String>) {
    let mut images: Vec<crate::llm::ImagePart> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    for raw in task.split_whitespace() {
        let Some(path) = ref_path(raw) else {
            continue;
        };
        let Some(media_type) = image_media_type(path) else {
            continue;
        };
        let full = cwd.join(path);
        match std::fs::metadata(&full) {
            Ok(meta) if meta.len() > MAX_IMAGE_BYTES => notes.push(format!(
                "@{path} is {} bytes, over the {} MiB image limit — not attached",
                meta.len(),
                MAX_IMAGE_BYTES / 1024 / 1024
            )),
            Ok(meta) if meta.len() == 0 => {
                notes.push(format!("@{path} is empty — not attached"));
            }
            Ok(_) => match std::fs::read(&full) {
                Ok(bytes) => images.push(crate::llm::ImagePart::new(media_type, &bytes)),
                Err(e) => notes.push(format!("cannot read @{path}: {e}")),
            },
            Err(_) => notes.push(format!("@{path} does not exist — not attached")),
        }
    }
    (images, notes)
}

#[cfg(test)]
mod tests {
    use crate::agent::tests::agent_with;
    use crate::agent::AgentError;
    use crate::llm::LlmResponse;

    use super::*;

    #[test]
    fn expands_file_refs_and_reports_failures() {
        let d = std::env::temp_dir().join(format!("kazi-refs-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.txt"), "hello file").unwrap();

        let out = expand_file_refs("summarize @a.txt please", &d);
        assert!(out.contains("[attached @a.txt"), "got: {out}");
        assert!(out.contains("hello file"));

        let miss = expand_file_refs("read @missing.rs", &d);
        assert!(miss.contains("cannot attach @missing.rs"));

        assert_eq!(expand_file_refs("no refs here", &d), "no refs here");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn file_ref_names_lists_dedupes_and_strips_punctuation() {
        assert_eq!(
            file_ref_names("compare @a.txt, @b.rs and @a.txt again"),
            vec!["a.txt".to_string(), "b.rs".to_string()]
        );
        assert_eq!(
            file_ref_names("email me at @home."),
            vec!["home".to_string()]
        );
        assert!(file_ref_names("no refs here").is_empty());
        assert!(file_ref_names("@").is_empty());
    }

    #[tokio::test]
    async fn images_are_attached_or_refused_before_the_request() {
        let dir = std::env::temp_dir().join(format!("kazi-img-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("shot.png"), b"PNGDATA").unwrap();
        std::fs::write(dir.join("note.txt"), "text").unwrap();

        // images and text refs are separated: png -> part, txt -> inline text
        let task = "look at @shot.png and @note.txt";
        let (images, notes) = expand_image_refs(task, &dir);
        assert_eq!(images.len(), 1);
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(images[0].media_type, "image/png");
        let expanded = expand_file_refs(task, &dir);
        assert!(expanded.contains("note.txt"), "text ref inlined");
        assert!(expanded.contains("image attached @shot.png"));

        // a missing image is reported, not silently skipped
        let (images, notes) = expand_image_refs("see @nope.png", &dir);
        assert!(images.is_empty());
        assert!(notes[0].contains("does not exist"), "{notes:?}");

        // a provider marked vision = false refuses before any round runs
        let script = vec![LlmResponse {
            content: Some("should not be reached".into()),
            ..Default::default()
        }];
        let mut a = agent_with(script);
        a.vision = Some(false);
        let err = a
            .run_task_with_images("look", images_for(&dir), |_| {})
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::VisionUnsupported { .. }), "{err}");

        // ... while an unset flag sends them
        let mut b = agent_with(vec![LlmResponse {
            content: Some("seen".into()),
            ..Default::default()
        }]);
        b.vision = None;
        assert!(b
            .run_task_with_images("look", images_for(&dir), |_| {})
            .await
            .is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn images_for(dir: &std::path::Path) -> Vec<crate::llm::ImagePart> {
        let (images, _) = expand_image_refs("@shot.png", dir);
        images
    }

    #[test]
    fn image_media_types_are_a_whitelist() {
        assert_eq!(image_media_type("a.PNG"), Some("image/png"));
        assert_eq!(image_media_type("a.jpeg"), Some("image/jpeg"));
        assert_eq!(image_media_type("a.webp"), Some("image/webp"));
        assert_eq!(image_media_type("a.gif"), Some("image/gif"));
        assert_eq!(image_media_type("a.pdf"), None);
        assert_eq!(image_media_type("noext"), None);
    }
}
