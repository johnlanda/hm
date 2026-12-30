const DOC: &str = include_str!("../docs/writing-tasks.md");

const RULE_TEN: &str = "10. **One task, one pull request, one concern.**";
const RULE_ELEVEN: &str = "11. **Shape the plan for parallel work.**";
const AFTER: &str = "## After a stall";

#[test]
fn rule_eleven_exists() {
    let ten = DOC.find(RULE_TEN).expect("rule 10 present");
    let eleven = DOC.find(RULE_ELEVEN).expect("rule 11 present");
    let after = DOC.find(AFTER).expect("after a stall present");
    assert!(ten < eleven && eleven < after);
}

#[test]
fn rule_eleven_makes_the_four_points() {
    let start = DOC.find(RULE_ELEVEN).expect("rule 11 present");
    let end = DOC.find(AFTER).expect("after a stall present");
    let rule = &DOC[start..end];
    for word in ["needs", "scaffolding", "wiring", "same path"] {
        assert!(rule.contains(word), "rule 11 lacks {word}");
    }
}
