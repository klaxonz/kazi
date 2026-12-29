//! Back up the entire conversation before any workspace changes. Publish the
//! shortened history only after the caller has finished restoring files.
use std::{fs, io, path::Path};

use super::{
    catalog, complete_tool_batches, now_secs, parse_session, pick_branch_name, publish_branch,
    replace_file_checked, sessions_dir, validate_name, PreparedRewind, SessionError,
};
use crate::llm::{Message, Role};

fn read_session(path: &Path) -> io::Result<Vec<u8>> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Expected a regular session file at {}", path.display()),
        ));
    }
    fs::read(path)
}

/// `keep` is the message index of the selected user prompt, which is itself
/// removed. The backup is an ordinary, independently resumable branch.
pub(crate) fn prepare_rewind(
    name: &str,
    expected: &[Message],
    keep: usize,
    reserved: &[String],
) -> Result<PreparedRewind, SessionError> {
    validate_name(name)?;
    let dir = sessions_dir()?;
    let path = dir.join(format!("{name}.json"));
    let original = read_session(&path)?;
    let file = parse_session(&path, &original)?;
    if file.name != name || file.messages != expected {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The conversation changed. Reopen it and select the prompt again.",
        )
        .into());
    }
    if !matches!(expected.get(keep), Some(message) if message.role == Role::User) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Select a user prompt to rewind to.",
        )
        .into());
    }
    if !complete_tool_batches(&expected[..keep]) || !complete_tool_batches(&expected[keep..]) {
        return Err(SessionError::Malformed(
            path,
            "The conversation contains incomplete or unmatched tool calls.".into(),
        ));
    }
    let backup = pick_branch_name(&dir, name, None, reserved, "-before-rewind")?;
    let (branch, copy) = publish_branch(&dir, name, backup, file)?;
    Ok(PreparedRewind {
        backup: branch.name,
        source: name.to_owned(),
        dir,
        original,
        copy,
        keep,
    })
}

pub(crate) fn commit_rewind(prepared: PreparedRewind) -> Result<(), SessionError> {
    let PreparedRewind {
        backup,
        source,
        dir,
        original,
        copy,
        keep,
    } = prepared;
    validate_name(&backup)?;
    let path = dir.join(format!("{source}.json"));
    let mut file = parse_session(&path, &original)?;
    file.messages.truncate(keep);
    file.saved_at = now_secs();
    file.meta.active = super::activity_time();
    let json = serde_json::to_vec_pretty(&file)
        .map_err(|e| SessionError::Malformed(path.clone(), e.to_string()))?;
    // Compare after the temporary file has been flushed, immediately before
    // the atomic rename. A failed comparison also removes the temporary file.
    replace_file_checked(&path, &json, || {
        if read_session(&dir.join(format!("{backup}.json")))? != copy {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "The recovery copy changed. The conversation was not shortened.",
            ));
        }
        if read_session(&path)? != original {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "The session changed during rewind. Reopen it to review the latest conversation.",
            ));
        }
        Ok(())
    })?;
    let _ = catalog::touch(&dir, &source);
    Ok(())
}
