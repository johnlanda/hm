//! The numbered `Requirements` section of a goal (rule G2a of `docs/planner.md`).
//!
//! A section is recognised by structure only; the text is never judged.

const MAX_ITEMS: usize = 20;
const MAX_BYTES: usize = 600;

fn is_heading(line: &str) -> bool {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    line == "Requirements"
        || ((1..=6).contains(&hashes) && line[hashes..].strip_prefix(' ') == Some("Requirements"))
}

/// `<digits>. <rest>` with no leading white space: the digits and the rest.
fn item_start(line: &str) -> Option<(&str, &str)> {
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let rest = line[digits..].strip_prefix(". ")?;
    Some((&line[..digits], rest))
}

/// The item texts of the goal's first `Requirements` section, in order; None
/// when the goal has no section.
pub fn parse(goal: &str) -> Result<Option<Vec<String>>, String> {
    let mut lines = goal
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .skip_while(|l| !is_heading(l))
        .skip(1)
        .skip_while(|l| l.trim().is_empty())
        .peekable();
    if !lines.peek().is_some_and(|l| item_start(l).is_some()) {
        return Ok(None);
    }
    // Each item's trimmed, non-blank lines.
    let mut items: Vec<Vec<&str>> = Vec::new();
    for line in lines {
        if let Some((num, rest)) = item_start(line) {
            let n = items.len() + 1;
            if num.parse::<usize>().ok() != Some(n) {
                return Err(if n == 1 {
                    format!("G2a: requirement {num} is the first; it must be 1")
                } else {
                    format!("G2a: requirement {num} follows requirement {}", n - 1)
                });
            }
            items.push(vec![rest.trim()]);
        } else if line.trim().is_empty() || line.starts_with([' ', '\t']) {
            if let Some(item) = items.last_mut() {
                item.push(line.trim());
            }
        } else {
            break;
        }
    }
    // Numbering is settled; now each refusal is checked over the whole section.
    let texts: Vec<String> = items
        .iter()
        .map(|item| {
            let kept: Vec<&str> = item.iter().copied().filter(|p| !p.is_empty()).collect();
            kept.join(" ")
        })
        .collect();
    if let Some(i) = texts.iter().position(String::is_empty) {
        return Err(format!("G2a: requirement {} is empty", i + 1));
    }
    if texts.len() > MAX_ITEMS {
        return Err(format!(
            "G2a: requirement {}: at most {MAX_ITEMS} requirements are allowed",
            MAX_ITEMS + 1
        ));
    }
    if let Some(i) = texts.iter().position(|t| t.len() > MAX_BYTES) {
        return Err(format!(
            "G2a: requirement {} is {} bytes, more than {MAX_BYTES}",
            i + 1,
            texts[i].len()
        ));
    }
    Ok(Some(texts))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(g: &str) -> Vec<String> {
        parse(g).unwrap().unwrap()
    }

    fn refused(g: &str) -> String {
        parse(g).unwrap_err()
    }

    #[test]
    fn no_section() {
        assert_eq!(parse("Do it.\n1. not under a heading"), Ok(None));
        assert_eq!(parse("Requirements\nsome prose\n1. x"), Ok(None));
        assert_eq!(parse("Requirements"), Ok(None));
        assert_eq!(
            parse("#Requirements\n1. x\n#### # Requirements\n1. y"),
            Ok(None)
        );
    }

    #[test]
    fn headings() {
        assert_eq!(items("Goal\nRequirements\n1. a"), ["a"]);
        assert_eq!(items("Goal\n## Requirements\n\n1. a"), ["a"]);
        assert_eq!(items("###### Requirements\n1. a"), ["a"]);
        assert_eq!(parse("####### Requirements\n1. a"), Ok(None));
    }

    #[test]
    fn items_join_and_section_ends() {
        let g = "Requirements\n1. first\n   cont  \n\n\tmore\n2. second\n3. third\n\n  tail\nLimits\n4. no";
        assert_eq!(items(g), ["first cont more", "second", "third tail"]);
        assert_eq!(
            items("Requirements\r\n1. a\r\n  b\r\n2. c\r\n"),
            ["a b", "c"]
        );
        // A later Requirements line is prose.
        assert_eq!(items("Requirements\n1. a\nX\nRequirements\n1. b"), ["a"]);
    }

    #[test]
    fn numbering() {
        let e = refused("Requirements\n1. a\n3. b");
        assert_eq!(e, "G2a: requirement 3 follows requirement 1");
        let e = refused("Requirements\n2. a");
        assert_eq!(e, "G2a: requirement 2 is the first; it must be 1");
    }

    #[test]
    fn empty_item() {
        assert_eq!(
            refused("Requirements\n1. a\n2. \n3. c"),
            "G2a: requirement 2 is empty"
        );
        assert_eq!(
            refused("Requirements\n1. \n\n  \n2. b"),
            "G2a: requirement 1 is empty"
        );
    }

    #[test]
    fn precedence() {
        // Numbering beats an earlier empty item.
        assert_eq!(
            refused("Requirements\n1. \n3. text"),
            "G2a: requirement 3 follows requirement 1"
        );
        let big = "a".repeat(601);
        // Numbering beats an earlier oversized item.
        assert_eq!(
            refused(&format!("Requirements\n1. {big}\n3. x")),
            "G2a: requirement 3 follows requirement 1"
        );
        // Empty beats an earlier oversized item.
        assert_eq!(
            refused(&format!("Requirements\n1. {big}\n2. ")),
            "G2a: requirement 2 is empty"
        );
        // The 21st item beats an earlier oversized item.
        let body: Vec<String> = (2..=21).map(|i| format!("{i}. x")).collect();
        let e = refused(&format!("Requirements\n1. {big}\n{}", body.join("\n")));
        assert_eq!(
            e,
            "G2a: requirement 21: at most 20 requirements are allowed"
        );
    }

    #[test]
    fn counts() {
        let many = |n: usize| {
            let body: Vec<String> = (1..=n).map(|i| format!("{i}. x")).collect();
            format!("Requirements\n{}", body.join("\n"))
        };
        assert_eq!(items(&many(20)).len(), 20);
        let e = refused(&many(21));
        assert_eq!(
            e,
            "G2a: requirement 21: at most 20 requirements are allowed"
        );
    }

    #[test]
    fn sizes() {
        let g = |n: usize| format!("Requirements\n1. ok\n2. {}", "a".repeat(n));
        assert_eq!(items(&g(600))[1].len(), 600);
        assert_eq!(
            refused(&g(601)),
            "G2a: requirement 2 is 601 bytes, more than 600"
        );
    }
}
