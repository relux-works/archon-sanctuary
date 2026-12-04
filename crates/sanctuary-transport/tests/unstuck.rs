//! Auto-Unstuck rules (HS-SUP-005, HS-WAKE-005..008). Every config path is an
//! explicit temp file so no live operator config is read.

mod common;
use common::*;
use sanctuary_transport::{UnstuckRule, add_unstuck_rule, builtin_unstuck_rules, is_input_ready, load_unstuck_rules, test_unstuck_text};

// Claim: exactly the 8 built-in rules ship, with unique ids.
#[test]
fn eight_builtin_rules() {
    let rules = builtin_unstuck_rules();
    assert_eq!(rules.len(), 8);
    let mut ids: Vec<_> = rules.iter().map(|r| r.id.clone()).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 8);
    assert!(ids.iter().any(|i| i == "codex-stay-on-model"));
}

// Claim: a custom rule is persisted (0600) and merged after the built-ins;
// an invalid regex is refused and leaves the config unchanged.
#[test]
fn add_and_load_custom_rule() -> TestResult {
    let home = tmp_home()?;
    let path = home.path().join("unstuck.json");
    let rule = UnstuckRule {
        id: "custom-retry".to_owned(),
        harness: "claude".to_owned(),
        match_regex: "(?i)overloaded".to_owned(),
        action: "text".to_owned(),
        payload: "retry please".to_owned(),
        cooldown_ms: 1000,
        max_retries: 2,
        ..UnstuckRule::default()
    };
    add_unstuck_rule(Some(&path), rule)?;
    let before = std::fs::read(&path)?;
    let bad = UnstuckRule { id: "bad".to_owned(), match_regex: "(".to_owned(), action: "text".to_owned(), payload: "x".to_owned(), ..UnstuckRule::default() };
    assert!(add_unstuck_rule(Some(&path), bad).is_err());
    assert_eq!(std::fs::read(&path)?, before);
    let rules = load_unstuck_rules(Some(&path))?;
    assert_eq!(rules.len(), 9);
    let m = test_unstuck_text(Some(&path), "claude", "API Overloaded, try later")?.ok_or("no match")?;
    assert_eq!(m.rule_id, "custom-retry");
    assert!(test_unstuck_text(Some(&path), "codex", "API Overloaded, try later")?.is_none());
    Ok(())
}

// Claim: the classifier reports an empty prompt as ready and an active
// generation indicator as not ready.
#[test]
fn input_ready_classifier() {
    assert!(is_input_ready("some output\n❯ ").0);
    let (ready, reason) = is_input_ready("Thinking…\nesc to interrupt\n❯ ");
    assert!(!ready);
    assert_eq!(reason, "agent_generating");
}
