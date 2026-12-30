//! A goal stays inside one ordinary task loop. Resuming consumes the
//! remaining allowance and never replays history or pre-authorizes a call.
use super::{Agent, AgentError, ToolCall};
use crate::agent::goal::State;

impl Agent {
    pub(super) fn check_goal(&self) -> Result<(), AgentError> {
        let Some(shared) = &self.goal else {
            return Ok(());
        };
        let g = shared.lock().unwrap();
        match g.state {
            State::Stopped => Err(AgentError::Cancelled),
            State::Paused => Err(AgentError::GoalPaused(g.reason.clone())),
            _ if self.ctx.permission.get() == crate::tools::PermissionMode::Plan => Err(
                AgentError::GoalPaused("Plan mode requires review first".into()),
            ),
            _ => Ok(()),
        }
    }

    pub(super) fn goal_allowance(&self) -> Result<(u32, f64), AgentError> {
        let Some(shared) = &self.goal else {
            return Ok((self.max_rounds, 0.0));
        };
        self.check_goal()?;
        let g = shared.lock().unwrap();
        let rounds = self.max_rounds.saturating_sub(g.rounds);
        if rounds == 0 {
            return Err(AgentError::RoundsExceeded(self.max_rounds));
        }
        if let Some(budget) = self.max_usd_per_task {
            if g.spent >= budget {
                return Err(AgentError::BudgetExceeded {
                    spent: g.spent,
                    budget,
                });
            }
            if self.price.is_none() {
                return Err(AgentError::GoalPaused(
                    "Cost budget cannot be checked without model prices".into(),
                ));
            }
        }
        Ok((rounds, g.spent))
    }

    pub(super) fn update_goal_cost(&self, prior: f64) -> Option<f64> {
        let spent = self.cost_usd().map(|cost| prior + cost);
        if let (Some(shared), Some(total)) = (&self.goal, spent) {
            shared.lock().unwrap().spent = total;
        }
        spent
    }

    pub(super) fn guard_batch(&self, calls: &[ToolCall]) -> Option<String> {
        let shared = self.goal.as_ref()?;
        let mut goal = shared.lock().unwrap();
        if goal.state != State::Running {
            return Some("Goal no longer active".into());
        }
        if calls.iter().any(|c| c.name == "goal_check") {
            return (calls.len() != 1).then(|| {
                "Send goal_check alone before acting. No tools in this batch ran.".into()
            });
        }
        // Reviews may delay applying writes until the end of a batch.
        // A check from that same batch cannot certify the reviewed files.
        if calls.iter().any(|call| call.name == "run_command")
            && calls
                .iter()
                .any(|call| crate::tools::is_edit_tool(&call.name))
        {
            return Some("Separate edits from verification. No tools in this batch ran.".into());
        }
        if let Err(reason) = calls
            .iter()
            .try_for_each(|call| goal.guard_in(call, &self.ctx.cwd))
        {
            goal.pause(&reason);
            return Some(reason);
        }
        None
    }

    pub(super) fn goal_instruction(&self) -> String {
        let mut instruction = self.plan_directive().to_owned();
        if let Some(goal) = &self.goal {
            instruction.push_str("\n\n");
            instruction.push_str(&goal.lock().unwrap().directive());
        }
        instruction
    }

    pub(super) fn accept_answer(&self) -> Result<bool, AgentError> {
        let Some(shared) = &self.goal else {
            return Ok(true);
        };
        self.check_goal()?;
        let done = shared.lock().unwrap().finish_answer();
        self.check_goal()?;
        Ok(done)
    }
}
