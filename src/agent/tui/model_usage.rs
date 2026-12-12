use super::Screen;
use crate::llm::Usage;

#[derive(Default)]
pub(super) struct ModelStats {
    successes: u64,
    failures: u64,
    tokens_in: u64,
    tokens_out: u64,
    timed_output: u64,
    latency_ms: u64,
    first_ms: u64,
    samples: u64,
    priced: u64,
    cost: f64,
}

impl ModelStats {
    pub(super) fn fail(&mut self) {
        self.failures += 1;
    }

    pub(super) fn record(
        &mut self,
        success: bool,
        usage: &Usage,
        cost: Option<f64>,
        latency: u64,
        first: Option<u64>,
    ) {
        if success {
            self.successes += 1;
        } else {
            self.fail();
        }
        self.tokens_in += usage.input_tokens.unwrap_or_default();
        self.tokens_out += usage.output_tokens.unwrap_or_default();
        if let (Some(output), true) = (usage.output_tokens, latency > 0) {
            self.timed_output += output;
            self.latency_ms += latency;
        }
        if let Some(ms) = first {
            self.first_ms += ms;
            self.samples += 1;
        }
        if let Some(usd) = cost {
            self.priced += 1;
            self.cost += usd;
        }
    }

    fn report(&self) -> String {
        let attempts = self.successes + self.failures;
        let percent = (100 * self.successes)
            .checked_div(attempts)
            .unwrap_or_default();
        let first = self
            .first_ms
            .checked_div(self.samples)
            .map_or_else(|| "—".into(), |ms| format!("{ms} ms"));
        let speed = self
            .timed_output
            .saturating_mul(1000)
            .checked_div(self.latency_ms)
            .map_or_else(|| "—".into(), |rate| format!("{rate} tok/s"));
        let cost = match self.priced {
            0 => "unpriced".into(),
            count if count == attempts => crate::agent::console::money(self.cost),
            _ => format!("{} known", crate::agent::console::money(self.cost)),
        };
        format!(
            "  {}/{attempts} ok ({percent}%) · first {first} · {speed}\n  {} in · {} out · {cost}",
            self.successes, self.tokens_in, self.tokens_out
        )
    }
}

impl Screen {
    pub(super) fn record_model_run(&mut self, success: bool) {
        let model = self
            .active_model_id()
            .unwrap_or_else(|| self.provider_model.clone());
        let usage = Usage {
            input_tokens: Some(self.tokens_in),
            output_tokens: (self.tokens_out > 0).then_some(self.tokens_out),
            ..Default::default()
        };
        self.model_stats.entry(model).or_default().record(
            success,
            &usage,
            self.task_cost,
            self.llm_ms,
            self.first_token_ms,
        );
    }

    pub(super) fn model_report(&self) -> String {
        if self.model_stats.is_empty() {
            return "No completed model attempts in this run".into();
        }
        let mut report = String::from("Models this run · includes delegated tasks");
        for (id, stats) in &self.model_stats {
            report.push_str(&format!("\n{id}\n{}", stats.report()));
        }
        report
    }

    pub(super) fn reset_usage(&mut self) {
        self.total_in = 0;
        self.total_out = 0;
        self.total_cache = 0;
        self.total_prompt = 0;
        self.last_cache_pct = None;
        self.last_toks = None;
        if !self.busy {
            self.first_token_ms = None;
        }
        self.tasks_done = 0;
        self.model_stats.clear();
        self.session_cost = 0.0;
        self.cost_known = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_is_weighted_and_missing_samples_do_not_reduce_ttft() {
        let mut stats = ModelStats::default();
        let usage = Usage {
            input_tokens: Some(40),
            output_tokens: Some(30),
            ..Default::default()
        };
        stats.record(true, &usage, Some(0.1), 1000, Some(200));
        stats.record(true, &usage, None, 2000, None);
        stats.fail();
        let report = stats.report();
        assert!(
            report.contains("2/3 ok (66%) · first 200 ms · 20 tok/s"),
            "{report}"
        );
        assert!(report.contains("80 in · 60 out"));
        assert!(report.contains("known"));
    }
}
