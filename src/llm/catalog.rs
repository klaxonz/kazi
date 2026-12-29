//! Provider-reported model capabilities. No inference from model names.
use serde_json::Value;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelInfo {
    pub id: String,
    pub levels: Vec<String>,
    pub max_output_tokens: Option<u32>,
}

impl ModelInfo {
    pub fn parse_list(data: &Value) -> Vec<Self> {
        data["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Self::parse)
            .collect()
    }

    fn parse(row: &Value) -> Option<Self> {
        let id = row["id"].as_str()?.to_owned();
        let max_output_tokens = row["max_output_tokens"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0);
        let mut levels = Vec::new();
        let mut add = |s: &str| {
            if !s.is_empty()
                && s.len() <= 64
                && s.chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
                && !levels.iter().any(|v| v == s)
            {
                levels.push(s.to_owned());
            }
        };
        for field in [
            "reasoning_levels",
            "supported_reasoning_levels",
            "supported_reasoning_efforts",
        ] {
            if let Some(values) = row[field].as_array() {
                for value in values {
                    if value.get("supported") == Some(&Value::Bool(false)) {
                        continue;
                    }
                    if let Some(s) = value.as_str().or_else(|| value["effort"].as_str()) {
                        add(s);
                    }
                }
            }
        }
        let native = &row["capabilities"]["effort"];
        if native["supported"] != false {
            if let Some(entries) = native.as_object() {
                let mut supported = entries
                    .iter()
                    .filter(|(_, v)| v["supported"] == true)
                    .map(|(k, _)| k.as_str())
                    .collect::<Vec<_>>();
                // Capability flags form an unordered map. Keep array order above.
                let order = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];
                supported.sort_by_key(|s| order.iter().position(|v| v == s).unwrap_or(order.len()));
                for level in supported {
                    add(level);
                }
            }
        }
        Some(Self {
            id,
            levels,
            max_output_tokens,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn exact_levels_preserve_order_and_do_not_infer_from_boolean_support() {
        let rows = ModelInfo::parse_list(&json!({"data":[
            {"id":"a/b","reasoning_levels":["none","low","high","max"],
             "supported_reasoning_levels":[{"effort":"low"},{"effort":"max"}],"max_output_tokens":98304},
            {"id":"b","reasoning":true},
            {"id":"c","supported_reasoning_levels":[{"effort":"peak"}, {"effort":"tiny"}, {"effort":"absent","supported":false}, {"effort":"bad\nvalue"}]},
            {"id":"d","capabilities":{"effort":{"supported":true,"low":{"supported":true},"high":{"supported":true},"max":{"supported":false}}}}
        ]}));
        assert_eq!(rows[0].levels, ["none", "low", "high", "max"]);
        assert_eq!(rows[0].max_output_tokens, Some(98304));
        assert!(rows[1].levels.is_empty());
        assert_eq!(rows[2].levels, ["peak", "tiny"]);
        assert_eq!(rows[3].levels, ["low", "high"]);
    }
}
