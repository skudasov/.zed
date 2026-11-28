use anyhow::{Context, Result, bail};
use regex::Regex;

pub struct Rule {
    app: Regex,
    re: Regex,
    to: Option<String>,
    label: String,
}

/// Something worth showing: on the edge `from -> to`, or under `from` when `to` is None.
#[derive(Debug, PartialEq)]
pub struct Event {
    pub from: String,
    pub to: Option<String>,
    pub text: String,
    /// the log line contained "ERROR"
    pub error: bool,
}

/// One rule per line: `app regex | line regex | target app or - | label`. `#` starts a comment.
/// Target and label may use `$1`.. from the line regex.
// shortcut: fields split on " | ", so a regex can't contain " | " (use `|` without spaces)
pub fn parse(src: &str) -> Result<Vec<Rule>> {
    let mut rules = vec![];
    for (n, line) in src.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let f: Vec<&str> = line.split(" | ").map(str::trim).collect();
        let [app, re, to, label] = f[..] else { bail!("rules line {}: want 4 fields, got {}", n + 1, f.len()) };
        let ctx = || format!("rules line {}", n + 1);
        rules.push(Rule {
            app: Regex::new(&format!("^(?:{app})$")).with_context(ctx)?,
            re: Regex::new(re).with_context(ctx)?,
            to: (to != "-").then(|| to.into()),
            label: label.into(),
        });
    }
    Ok(rules)
}

/// First matching rule wins.
pub fn apply(rules: &[Rule], app: &str, line: &str) -> Option<Event> {
    rules.iter().filter(|r| r.app.is_match(app)).find_map(|r| {
        let caps = r.re.captures(line)?;
        let expand = |tpl: &str| {
            let mut s = String::new();
            caps.expand(tpl, &mut s);
            s
        };
        Some(Event { from: app.into(), to: r.to.as_deref().map(expand), text: expand(&r.label), error: line.contains("ERROR") })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_lines() {
        let rules = parse("# c\norders | charging order (\\d+) amount=(\\d+) | payments | charge $$$2 for #$1\norders | stored | - | ok").unwrap();
        let ev = apply(&rules, "orders", "INFO charging order 3 amount=21").unwrap();
        assert_eq!(ev, Event { from: "orders".into(), to: Some("payments".into()), text: "charge $21 for #3".into(), error: false });
        assert_eq!(apply(&rules, "orders", "order 3 stored").unwrap().to, None);
        assert!(apply(&rules, "gateway", "order 3 stored").is_none());
        assert!(parse("a | b | c").is_err());
    }

    #[test]
    fn app_regex_and_dynamic_target() {
        let rules = parse("agent-.* | ask (\\S+) | agent-$1 | hi\napproval | sent to (\\S+) | $1 | req").unwrap();
        assert!(apply(&rules, "agent-a", "ask b").is_some());
        assert!(apply(&rules, "xagent-a", "ask b").is_none(), "app regex is anchored");
        let ev = apply(&rules, "approval", "ERROR sent to agent-b").unwrap();
        assert_eq!((ev.to.as_deref(), ev.error), (Some("agent-b"), true));
    }
}
