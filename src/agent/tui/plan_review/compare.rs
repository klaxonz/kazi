//! Align exact steps first. Within rewritten spans, prefer related phrases
//! over positional matches. No alignment ever transfers a user's comment.
use super::Step;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(super) enum Change {
    Same,
    Added,
    Changed(usize),
}

#[derive(Default)]
pub(super) struct Comparison {
    pub changes: Vec<Change>,
    pub removed: Vec<usize>,
}

fn grams(text: &str) -> Vec<(char, char)> {
    let chars: Vec<_> = text
        .chars()
        .filter(|c| c.is_alphanumeric())
        .take(96)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let mut result: Vec<_> = chars.windows(2).map(|s| (s[0], s[1])).collect();
    result.sort_unstable();
    result.dedup();
    result
}

fn similarity(a: &[(char, char)], b: &[(char, char)]) -> u32 {
    let (mut i, mut j, mut hits) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                i += 1;
                j += 1;
                hits += 1;
            }
        }
    }
    let score = 200 * hits / (a.len() + b.len()).max(1);
    if score >= 32 {
        score as u32
    } else {
        0
    }
}

impl Comparison {
    pub(super) fn between(old: &[Step], new: &[Step]) -> Self {
        let (n, m) = (old.len(), new.len());
        let mut changes = vec![Change::Added; m];
        let mut removed = vec![];
        // Limit comparison work from arbitrary tool output. For oversized
        // proposals report unmatched rows as removals and additions.
        if n.saturating_mul(m) > 100_000 || n == 0 || m == 0 {
            for (i, item) in old.iter().enumerate() {
                if new.get(i).is_some_and(|s| s.0 == item.0) {
                    changes[i] = Change::Same;
                } else {
                    removed.push(i);
                }
            }
            return Self { changes, removed };
        }
        let left: Vec<_> = old.iter().map(|s| grams(&s.0)).collect();
        let right: Vec<_> = new.iter().map(|s| grams(&s.0)).collect();
        let score = |i: usize, j: usize| {
            if old[i].0 == new[j].0 {
                100_000
            } else {
                similarity(&left[i], &right[j])
            }
        };
        let at = |i: usize, j: usize| i * (m + 1) + j;
        let mut dp = vec![0; (n + 1) * (m + 1)];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                dp[at(i, j)] = (score(i, j) + dp[at(i + 1, j + 1)])
                    .max(dp[at(i + 1, j)])
                    .max(dp[at(i, j + 1)]);
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < n && j < m {
            let s = score(i, j);
            // An isolated one-for-one replacement can have entirely
            // different wording. In longer gaps never pair by index alone.
            let isolated = (i == 0 && j == 0 || i > 0 && j > 0 && old[i - 1].0 == new[j - 1].0)
                && (i + 1 == n && j + 1 == m
                    || i + 1 < n && j + 1 < m && old[i + 1].0 == new[j + 1].0);
            if (s > 0 || isolated) && dp[at(i, j)] == s + dp[at(i + 1, j + 1)] {
                changes[j] = if old[i].0 == new[j].0 {
                    Change::Same
                } else {
                    Change::Changed(i)
                };
                i += 1;
                j += 1;
            } else if dp[at(i + 1, j)] >= dp[at(i, j + 1)] {
                removed.push(i);
                i += 1;
            } else {
                j += 1;
            }
        }
        removed.extend(i..n);
        Self { changes, removed }
    }
}
