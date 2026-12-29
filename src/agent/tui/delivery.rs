//! Route each busy draft to exactly one destination in the owning session.
//! Only the engine can mark a correction delivered. Missed text is never
//! silently turned into another model request.
use super::{runtime::handle_work_area_escape, Screen};
use crate::{agent::Steering, config::BusyEnter};
use std::{collections::HashMap, sync::atomic::AtomicBool};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Queue,
    Steer,
    Interrupt,
    Aside,
    Expired,
}

impl Mode {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Queue => "Queue",
            Self::Steer => "Steer",
            Self::Interrupt => "Stop & send",
            Self::Aside => "BTW",
            Self::Expired => "Turn ended",
        }
    }
    fn next(self) -> Self {
        match self {
            Self::Queue => Self::Steer,
            Self::Steer => Self::Interrupt,
            Self::Interrupt => Self::Aside,
            Self::Aside | Self::Expired => Self::Queue,
        }
    }
}

#[derive(Default)]
pub(super) struct Delivery {
    pub default: BusyEnter,
    pub choice: Option<Mode>,
    pub handle: Option<Steering>,
    interrupt: Option<String>,
    held: HashMap<String, Vec<String>>,
}

impl Screen {
    pub(super) fn send_mode(&self) -> Mode {
        self.delivery.choice.unwrap_or(match self.delivery.default {
            BusyEnter::Steer if self.delivery.handle.is_some() => Mode::Steer,
            _ => Mode::Queue,
        })
    }

    pub(super) fn cycle_delivery(&mut self) {
        if self.cancelling || self.delivery.handle.is_none() {
            self.flash("Wait for a running task · Alt+B asks aside");
            return;
        }
        let mode = self.send_mode().next();
        self.delivery.choice = Some(mode);
        if self.has_approval() {
            self.approval_draft_focus = true;
        }
        self.flash(match mode {
            Mode::Steer => "Steer · next decision · cannot undo a running command",
            Mode::Interrupt => "Stop & send · Enter stops the current turn first",
            Mode::Queue | Mode::Expired => "Queue · after this turn",
            Mode::Aside => "BTW · temporary · no tools or history",
        });
    }

    pub(super) fn route_draft(&mut self, text: String, cancel: Option<&AtomicBool>) {
        let mode = self.send_mode();
        self.delivery.choice = None;
        match mode {
            Mode::Queue => self.enqueue(text),
            Mode::Aside => self.ask_btw(&text),
            Mode::Steer if !self.cancelling && self.delivery.handle.is_some() => {
                if let Some(steering) = &self.delivery.handle {
                    steering.push(text);
                }
            }
            Mode::Interrupt if cancel.is_some() && !self.cancelling => {
                self.delivery.interrupt = Some(text);
                handle_work_area_escape(self, cancel);
                self.deny_pending_approvals("stopped before replacement");
                self.changeset_reply.take();
                if matches!(self.overlay, Some(super::overlay::Overlay::Changeset(_))) {
                    self.close_overlay();
                }
            }
            _ => self.hold_delivery(text),
        }
    }

    fn hold_delivery(&mut self, text: String) {
        self.delivery
            .held
            .entry(self.session_name.clone())
            .or_default()
            .push(text);
    }

    pub(super) fn has_unsent_delivery(&self) -> bool {
        self.delivery.interrupt.is_some()
            || self.delivery.held.values().any(|v| !v.is_empty())
            || self
                .delivery
                .handle
                .as_ref()
                .is_some_and(|h| !h.pending().is_empty())
    }

    pub(super) fn delivery_status(&self) -> Option<String> {
        if self.delivery.interrupt.is_some() {
            return Some("Stopping · waiting for tool results before sending".into());
        }
        if let Some(handle) = &self.delivery.handle {
            let pending = handle.pending();
            if let Some((_, text)) = pending.last() {
                return Some(format!(
                    "Steer pending {} · Alt+U withdraw · {}",
                    pending.len(),
                    crate::tools::clip_line(text, 80)
                ));
            }
        }
        if let Some(held) = self
            .delivery
            .held
            .get(&self.session_name)
            .filter(|v| !v.is_empty())
        {
            return Some(format!(
                "Not delivered {} · Alt+U edit · {}",
                held.len(),
                crate::tools::clip_line(held.last()?, 80)
            ));
        }
        if self.has_approval() && self.approval_draft_focus && self.delivery.choice.is_some() {
            return Some(format!(
                "Enter {} · Alt+M change · F2 review",
                self.send_mode().label()
            ));
        }
        None
    }

    pub(super) fn withdraw_delivery(&mut self) {
        let pending = self.delivery.handle.as_ref().and_then(|h| {
            let id = h.pending().last()?.0;
            h.withdraw(id)
        });
        let message = pending.or_else(|| self.delivery.held.get_mut(&self.session_name)?.pop());
        if let Some(message) = message {
            if self.input.has_unsent() {
                if self.input.has_parked_draft() {
                    self.hold_delivery(message);
                    self.flash("Restore the original draft first · Alt+U to edit");
                    return;
                }
                self.input.stage_command("");
            }
            self.input.set_text(message);
            self.draft_changed();
            self.delivery.choice = None;
            self.approval_draft_focus = self.has_approval();
            self.flash("Not sent · draft restored");
        } else {
            self.flash("No pending correction · delivered messages cannot be withdrawn");
        }
    }

    /// Only called after the agent runner returned its actual tool outcomes.
    pub(super) fn finish_delivery(&mut self) -> Option<String> {
        if self.delivery.default == BusyEnter::Steer
            && !self.input.text.trim().is_empty()
            && !self.input.is_command()
        {
            self.delivery.choice.get_or_insert(Mode::Steer);
        }
        if let Some(handle) = self.delivery.handle.take() {
            for (_, text) in handle.take_pending() {
                self.hold_delivery(text);
            }
        }
        if self.input.text.trim().is_empty() {
            self.delivery.choice = None;
        } else if matches!(self.delivery.choice, Some(Mode::Steer | Mode::Interrupt)) {
            // A queued task might start before the user presses Enter. Never
            // redirect a draft intended for its predecessor to that task.
            self.delivery.choice = Some(Mode::Expired);
        }
        let replacement = self.delivery.interrupt.take()?;
        if self.audit.tools.iter().any(|tool| tool.unknown_effect()) {
            self.hold_delivery(replacement);
            self.push_notice(
                super::Level::Warn,
                "Tool result unknown · verify /task before sending · Alt+U edit",
            );
            None
        } else {
            Some(replacement)
        }
    }
}
