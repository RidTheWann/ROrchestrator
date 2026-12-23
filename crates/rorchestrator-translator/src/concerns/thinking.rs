//! Effort level and thinking budget maps (`concerns/thinking.js`).

/// Levels from low to high.
pub const EFFORT_LEVELS: [&str; 6] = ["minimal", "low", "medium", "high", "xhigh", "max"];

/// `effortToBudget(effort)`: 0 means no thinking, `None` an unknown level.
pub fn effort_to_budget(effort: &str) -> Option<i64> {
    Some(match effort.to_lowercase().as_str() {
        "none" => 0,
        "minimal" => 512,
        "low" => 1024,
        "medium" => 8192,
        "high" => 24576,
        "xhigh" => 32768,
        "max" => 128_000,
        _ => return None,
    })
}

/// `effortToThinkingLevel(effort)`: Gemini 3+ cannot turn thinking off.
pub fn effort_to_thinking_level(effort: &str) -> String {
    let e = effort.to_lowercase();
    match jsval::trim(&e) {
        "none" | "off" => "minimal".into(),
        "max" => "high".into(),
        e => e.into(),
    }
}

/// `budgetToLevel(budget)`: nearest level, `None` for no thinking.
pub fn budget_to_level(budget: f64) -> Option<&'static str> {
    if budget.is_nan() || budget <= 0.0 {
        return None;
    }
    Some(match budget {
        b if b <= 768.0 => "minimal",
        b if b <= 4096.0 => "low",
        b if b <= 16384.0 => "medium",
        b if b <= 28672.0 => "high",
        b if b <= 80384.0 => "xhigh",
        _ => "max",
    })
}

/// `budgetToEffort(budget)`: Gemini thinkingBudget to reasoning_effort.
pub fn budget_to_effort(budget: f64) -> Option<&'static str> {
    if budget.is_nan() || budget <= 0.0 {
        return None;
    }
    Some(match budget {
        b if b <= 2048.0 => "low",
        b if b <= 16384.0 => "medium",
        _ => "high",
    })
}
