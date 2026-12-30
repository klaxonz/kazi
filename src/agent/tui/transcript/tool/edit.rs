//! Per-call edit cards. The task receipt is a net change, so a later edit of
//! the same path must never replace the diff already attached to an earlier call.
use std::path::Path;

use super::super::{Entry, Transcript};
use super::{ui, Span, Style, Theme, ToolCard, ToolOutcome, ToolState, UnicodeWidthStr};
use crate::tools::checkpoint::TaskChanges;

#[derive(Clone, Debug, Default)]
pub(in crate::agent::tui::transcript) enum Change {
    #[default]
    None,
    Review(usize, usize),
    Recorded {
        created: bool,
        undone: bool,
    },
}

impl Change {
    pub(in crate::agent::tui::transcript) fn recorded(&self) -> bool {
        matches!(self, Self::Recorded { .. })
    }

    pub(super) fn created(&self) -> bool {
        matches!(self, Self::Recorded { created: true, .. })
    }

    pub(in crate::agent::tui::transcript) fn undone(&self) -> bool {
        matches!(self, Self::Recorded { undone: true, .. })
    }
}

impl ToolCard {
    pub(in crate::agent::tui::transcript) fn in_review(&self) -> bool {
        matches!(self.change, Change::Review(..))
            || (crate::tools::is_edit_tool(&self.name) && self.output.starts_with("staged "))
    }

    // call_summary clips the *end* of long paths, including the filename.
    pub(in crate::agent::tui::transcript) fn restore_edit_target(&mut self) {
        if self.name == "move_file" {
            if let (Some(from), Some(to)) = (
                self.arguments["from"].as_str(),
                self.arguments["to"].as_str(),
            ) {
                self.summary = format!("{from} -> {to}");
            }
        } else if let Some(path) = self.arguments["path"].as_str() {
            if !self.summary.starts_with(path) {
                let suffix = self.summary.rsplit_once(" (").filter(|(_, s)| {
                    s.ends_with("B)") || s.ends_with(" lines)") || *s == "dry run)"
                });
                self.summary =
                    suffix.map_or_else(|| path.to_owned(), |(_, s)| format!("{path} ({s}"));
            }
        }
    }

    fn paths(&self) -> (Option<&str>, &str) {
        if self.name == "move_file" {
            let (from, to) = self.summary.split_once(" -> ").unwrap_or(("", ""));
            return (
                Some(self.arguments["from"].as_str().unwrap_or(from)),
                self.arguments["to"].as_str().unwrap_or(to),
            );
        }
        (
            None,
            self.arguments["path"]
                .as_str()
                .or_else(|| super::super::edited_path(self))
                .unwrap_or(&self.summary),
        )
    }
}

impl Transcript {
    pub(in crate::agent::tui) fn mark_review_pending(&mut self, files: &[(String, usize, usize)]) {
        let revision = self.alloc_stamp();
        for (entry, stamp) in self.entries.iter_mut().zip(&mut self.stamps).rev() {
            let Entry::Tool(card) = entry else { continue };
            if !card.state.pending() || !crate::tools::is_edit_tool(&card.name) {
                continue;
            }
            let (from, to) = card.paths();
            if let Some((_, added, removed)) = files.iter().find(|(path, _, _)| {
                let (src, dst) = if from.is_some() {
                    path.split_once(" -> ")
                        .map_or((None, path.as_str()), |(s, d)| (Some(s), d))
                } else {
                    (None, path.as_str())
                };
                src.map(Path::new) == from.map(Path::new) && Path::new(dst) == Path::new(to)
            }) {
                card.change = Change::Review(*added, *removed);
                *stamp = revision;
            }
        }
        self.bump();
    }

    pub(in crate::agent::tui::transcript) fn record_changes(
        &mut self,
        changes: &TaskChanges,
        undone: bool,
        cwd: &Path,
    ) {
        let revision = self.alloc_stamp();
        let find = |target: &str| {
            let target = cwd.join(target);
            changes.files.iter().find(|f| f.path == target)
        };
        let mut seen = std::collections::HashSet::new();
        let start = self
            .entries
            .iter()
            .rposition(|e| matches!(e, Entry::User { .. } | Entry::TaskReceipt(_)))
            .map_or(0, |i| i + 1);
        for (entry, stamp) in self.entries[start..]
            .iter_mut()
            .zip(&mut self.stamps[start..])
        {
            let Entry::Tool(card) = entry else { continue };
            if card.state != ToolState::Ok
                || !crate::tools::is_edit_tool(&card.name)
                || card.in_review()
                || card.output.starts_with("dry run:")
            {
                continue;
            }
            let (from, to) = card.paths();
            let Some(file) = find(to) else { continue };
            let first = seen.insert(&file.path);
            let created = first && file.created() && card.name == "write_file";
            // ToolEnd reads only the destination after a successful operation.
            // A delete has no destination and a move also removed its source.
            if card.name == "delete_file" && file.deleted() && first {
                card.diff = Some(file.unified_diff());
            } else if let Some(src) = from
                .and_then(find)
                .filter(|src| src.deleted() && first && seen.insert(&src.path))
            {
                card.diff = Some(format!("{}\n{}", src.unified_diff(), file.unified_diff()));
            } else if card.diff.is_none() && first {
                card.diff = Some(file.unified_diff());
            }
            card.change = Change::Recorded { created, undone };
            *stamp = revision;
        }
    }

    pub(in crate::agent::tui::transcript) fn mark_edits_undone(&mut self, receipt: usize) {
        let revision = self.alloc_stamp();
        for (entry, stamp) in self.entries[..receipt]
            .iter_mut()
            .zip(&mut self.stamps[..receipt])
            .rev()
        {
            match entry {
                Entry::Tool(card) => {
                    if let Change::Recorded { undone, .. } = &mut card.change {
                        *undone = true;
                        *stamp = revision;
                    }
                }
                Entry::User { .. } | Entry::TaskReceipt(_) => break,
                _ => {}
            }
        }
    }
}

pub(super) fn facts(card: &ToolCard, theme: Theme, outcome: ToolOutcome) -> Vec<Span<'static>> {
    let mut facts = Vec::new();
    if outcome.is_failure() {
        let color = if outcome == ToolOutcome::Failed {
            theme.err
        } else {
            theme.warn
        };
        let status = if card.output.starts_with("NOT written:") || outcome == ToolOutcome::Denied {
            format!("{}{}not written", outcome.label(), theme.separator())
        } else {
            outcome.label().into()
        };
        return vec![Span::styled(
            format!("  {status}"),
            Style::default().fg(color),
        )];
    }
    if card.in_review() {
        facts.push(Span::styled(
            "  staged for review",
            Style::default().fg(theme.warn),
        ));
    } else if card.change.undone() {
        facts.push(Span::styled("  undone", Style::default().fg(theme.warn)));
    } else if card.output.starts_with("reviewed + ")
        && card.output.contains(" — partially applied, ")
    {
        facts.push(Span::styled("  partial", Style::default().fg(theme.warn)));
    }
    let (added, removed) = match card.change {
        Change::Review(a, d) => (a, d),
        _ => card
            .diff
            .as_deref()
            .map(crate::diff::UnifiedDiff::counts)
            .unwrap_or_default(),
    };
    if added > 0 {
        facts.push(Span::styled(
            format!("  +{added}"),
            Style::default().fg(theme.add),
        ));
    }
    if removed > 0 {
        facts.push(Span::styled(
            format!("  -{removed}"),
            Style::default().fg(theme.del),
        ));
    }
    facts
}

pub(super) fn target(text: &str, width: usize, theme: Theme) -> String {
    let clip = |s: &str, w| ui::clip_middle(s, w, theme.glyphs.ellipsis);
    if let Some((src, dst)) = text.split_once(" -> ").filter(|_| width >= 16) {
        let available = width - 4;
        let a = src
            .width()
            .min((available / 2).max(available.saturating_sub(dst.width())));
        return format!("{} -> {}", clip(src, a), clip(dst, available - a));
    }
    let path = text
        .rsplit_once(" (")
        .filter(|(_, s)| s.ends_with("B)") || s.ends_with(" lines)"))
        .map_or(text, |(path, _)| path);
    clip(path, width)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tui::transcript::{TaskReceipt, TaskStatus};
    use crate::config::ToolDisplay;
    use crate::tools::checkpoint::Checkpointing;
    use std::fs;

    fn rows(t: &Transcript, width: u16) -> Vec<String> {
        t.rendered(Theme::default(), width)
            .lines
            .iter()
            .map(|row| {
                assert!(row.width() <= usize::from(width), "{row}");
                row.to_string()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .filter(|row| !row.is_empty())
            .collect()
    }

    #[test]
    fn staged_counts_never_look_like_success_or_survive_a_rejection() {
        let mut t = Transcript::new();
        let path = format!("{}config.py", "中文路径/".repeat(20));
        t.start_tool("a", "write_file", "中文路径/… (50B)");
        t.describe_call("a", None, serde_json::json!({"path":path}));
        t.mark_review_pending(&[(path.clone(), 2, 1)]);
        for mode in [
            ToolDisplay::Smart,
            ToolDisplay::Hidden,
            ToolDisplay::Compact,
            ToolDisplay::Detailed,
        ] {
            t.set_tool_display(mode);
            for width in [80, 120] {
                let heading = &rows(&t, width)[0];
                assert!(
                    heading.contains("config.py staged for review +2 -1"),
                    "{heading}"
                );
                assert!(!heading.contains(Theme::default().glyphs.ok));
            }
        }
        assert_eq!(t.search(&path).len(), 1);
        t.finish_tool(
            "a",
            "write_file",
            true,
            format!("NOT written: {path} — rejected by the user."),
            None,
            1,
        );
        for width in [80, 120] {
            let heading = &rows(&t, width)[0];
            assert!(
                heading.contains("config.py denied") && heading.contains("not written"),
                "{heading}"
            );
            assert!(!heading.contains("+2") && !heading.contains("review"));
        }
        assert!(t.diff_card(1).is_none());
    }

    #[test]
    fn receipt_keeps_each_edit_inspectable_through_undo() {
        let root = std::env::temp_dir().join(format!("kazi-edit-cards-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let cp = Checkpointing::new(root.join("store"));
        let epoch = cp.open_task_epoch("edits", 0, 0);
        let config = root.join("config.py");
        let new = root.join("fresh.py");
        let old = root.join("old.py");
        let moved = root.join("moved.py");
        let gone = root.join("gone.py");
        fs::write(&config, "timeout = 15\n").unwrap();
        fs::write(&old, "untouched\n").unwrap();
        fs::write(&gone, "obsolete\n").unwrap();
        for path in [&config, &new, &old, &moved, &gone] {
            cp.snapshot(path);
        }
        fs::write(&config, "timeout = 30\n").unwrap();
        fs::write(&new, "created\n").unwrap();
        fs::rename(&old, &moved).unwrap();
        fs::remove_file(&gone).unwrap();
        let changes = cp.task_changes(epoch).unwrap().unwrap();
        fs::remove_dir_all(&root).unwrap();

        let mut t = Transcript::new();
        let patch = "@@ -1 +1 @@\n-timeout = 15\n+timeout = 30";
        t.start_tool("w", "write_file", config.display().to_string());
        t.finish_tool("w", "write_file", false, "wrote", Some(patch.into()), 2);
        let before = rows(&t, 80).join("\n");
        assert!(
            before.contains("timeout = 15") && before.contains("timeout = 30"),
            "{before}"
        );
        t.start_tool("c", "write_file", new.display().to_string());
        t.finish_tool(
            "c",
            "write_file",
            false,
            "wrote",
            Some("@@ -0,0 +1 @@\n+created".into()),
            1,
        );
        t.start_tool(
            "m",
            "move_file",
            format!("{} -> {}", old.display(), moved.display()),
        );
        t.finish_tool("m", "move_file", false, "moved", None, 1);
        t.start_tool("d", "delete_file", gone.display().to_string());
        t.finish_tool("d", "delete_file", false, "deleted", None, 1);
        t.push_task_receipt(TaskReceipt {
            audit: Default::default(),
            id: 1,
            goal: "edits".into(),
            elapsed: Default::default(),
            status: TaskStatus::Completed,
            check: None,
            changes: Some(changes),
            undone: false,
        });
        for mode in [
            ToolDisplay::Smart,
            ToolDisplay::Hidden,
            ToolDisplay::Compact,
        ] {
            t.set_tool_display(mode);
            for width in [80, 120] {
                let lines = rows(&t, width);
                let visible = lines.join("\n");
                assert!(
                    visible.contains("View diff") && visible.contains("Undo"),
                    "{visible}"
                );
                assert!(
                    !visible.contains("Write ") && !visible.contains("timeout = 15"),
                    "{visible}"
                );
                assert!((0..4).all(|i| !t.entry_visible(i) && t.visible_owner(i) == 4));
            }
        }
        t.set_tool_display(ToolDisplay::Detailed);
        for width in [80, 120] {
            let lines = rows(&t, width);
            let find = |verb: &str| {
                lines
                    .iter()
                    .find(|row| row.contains(verb))
                    .unwrap_or_else(|| panic!("{lines:?}"))
            };
            let (w, c, m, d) = (
                find("Write "),
                find("Create "),
                find("Move "),
                find("Delete "),
            );
            assert!(w.contains("Write ") && w.contains("config.py +1 -1"), "{w}");
            assert!(c.contains("Create ") && c.contains("fresh.py +1"), "{c}");
            assert!(
                m.contains("Move ") && m.contains("old.py -> ") && m.contains("moved.py +1 -1"),
                "{m}"
            );
            assert!(d.contains("Delete ") && d.contains("gone.py -1"), "{d}");
        }
        assert!(t.diff_card(1).unwrap().2.contains("-obsolete"));
        let movement = t.diff_card(2).unwrap().2;
        assert!(movement.contains("-untouched") && movement.contains("+untouched"));
        assert_eq!(t.diff_card(4).unwrap().2, patch);
        assert_eq!(t.touched_files().len(), 4);
        t.mark_task_undone(epoch);
        assert!(t.touched_files().is_empty());
        let after = rows(&t, 80);
        assert_eq!(
            after.iter().filter(|line| line.contains("undone")).count(),
            4,
            "{after:?}"
        );
        assert!(!t.can_undo_task_result(epoch));
        assert_eq!(t.diff_card(4).unwrap().2, patch);

        // Replaying a different project restores the frozen diff for a relative
        // target. The workspace need not exist any more, and process cwd differs.
        let messages = [crate::llm::Message::user("edits")];
        let mut receipt: TaskReceipt =
            serde_json::from_slice(&serde_json::to_vec(t.last_task_receipt().unwrap()).unwrap())
                .unwrap();
        receipt.audit.turn = crate::agent::tui::recovery::Turn::capture(&messages, 0);
        receipt.audit.check_configured = true;
        let mut replay = Transcript::new();
        replay.push_user("edits");
        replay.start_tool("c", "write_file", "fresh.py (8B)");
        replay.finish_tool("c", "write_file", false, "wrote", None, 1);
        receipt.audit.project = Some(root.clone());
        replay.set_tool_display(ToolDisplay::Detailed);
        replay.restore_tasks([receipt].into());
        replay.restore_turn_receipts(&messages, &root);
        let lines = rows(&replay, 80);
        assert!(
            lines
                .iter()
                .any(|row| row.contains("Create fresh.py (8B) undone +1")),
            "{lines:?}"
        );
        assert!(replay.diff_card(1).unwrap().2.contains("+created"));
        assert!(replay.touched_files().is_empty());
    }

    #[test]
    fn delete_preview_is_not_a_workspace_edit() {
        let mut t = Transcript::new();
        t.start_tool("d", "delete_file", "notes.txt (dry run)");
        t.finish_tool(
            "d",
            "delete_file",
            false,
            "dry run: would delete notes.txt",
            None,
            1,
        );
        assert!(t.touched_files().is_empty());
        assert!(rows(&t, 80)[0].contains("dry run"));
    }
}
