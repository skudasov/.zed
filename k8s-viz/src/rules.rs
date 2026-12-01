use anyhow::{Context, Result, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

/// A labelled transparent rectangle for a k8s context or any other grouping.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Group {
    pub name: String,
    /// x, y, width, height
    pub rect: [f32; 4],
}

/// Default area for a group written without a full `rect`; the user can drag/resize it afterwards.
const DEFAULT_GROUP_RECT: [f32; 4] = [0.0, 0.0, 420.0, 300.0];

/// YAML form of a group: `rect` may be omitted, `[]`, `[x, y]`, or `[x, y, w, h]`.
#[derive(Deserialize)]
struct GroupSpec {
    name: String,
    #[serde(default)]
    rect: Option<Vec<f32>>,
}

impl GroupSpec {
    fn into_group(self) -> Group {
        let rect = match self.rect.as_deref() {
            Some([x, y, w, h]) => [*x, *y, *w, *h],
            Some([x, y]) => [*x, *y, DEFAULT_GROUP_RECT[2], DEFAULT_GROUP_RECT[3]],
            _ => DEFAULT_GROUP_RECT,
        };
        Group { name: self.name, rect }
    }
}

/// Camera saved in the rules file, so pan/zoom survive a restart.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct View {
    pub pan: [f32; 2],
    pub zoom: f32,
}

impl Default for View {
    fn default() -> Self {
        View { pan: [0.0, 0.0], zoom: 1.0 }
    }
}

/// How an event is drawn: on an edge (`Arrow`, `DotArrow`) or under its container (`Text`, `BoldText`).
#[derive(Debug, PartialEq, Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    Arrow,
    DotArrow,
    Text,
    BoldText,
}

/// One rule as written in the YAML file. `pod` and `container` are anchored regexes; a rule needs at
/// least one. `to` and `label` may use `$1`.. from `line`. No `to`: the label shows under the container.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Spec {
    pod: Option<String>,
    container: Option<String>,
    line: String,
    to: Option<String>,
    label: String,
    mode: Mode,
}

pub struct Rule {
    pod: Option<Regex>,
    container: Option<Regex>,
    /// `container` as written, for `names`
    container_src: Option<String>,
    re: Regex,
    to: Option<String>,
    label: String,
    mode: Mode,
}

/// Something worth showing: on the edge `from -> to`, or under `from` when `to` is None.
/// `from` is the container the line came from.
#[derive(Debug, PartialEq)]
pub struct Event {
    pub from: String,
    pub to: Option<String>,
    pub text: String,
    /// the log line contained "ERROR"
    pub error: bool,
    pub mode: Mode,
}

/// A source list, or named source presets.
#[derive(Deserialize)]
#[serde(untagged)]
enum Sources {
    List(Vec<String>),
    Presets(BTreeMap<String, Vec<String>>),
}

impl Default for Sources {
    fn default() -> Self {
        Sources::List(vec![])
    }
}

impl Sources {
    fn into_presets(self) -> BTreeMap<String, Vec<String>> {
        match self {
            Sources::List(list) => BTreeMap::from([("default".to_string(), list)]),
            Sources::Presets(presets) => presets,
        }
    }
}

/// A rules file: either a bare YAML list of rules, or a mapping with `sources` and `rules`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    #[serde(default)]
    default: Option<String>,
    /// how long an event label stays on screen, in ms
    #[serde(default)]
    event_ttl_ms: Option<u64>,
    /// box centers in the rules file
    #[serde(default)]
    layout: HashMap<String, [f32; 2]>,
    /// group rectangles embedded in the rules file
    #[serde(default)]
    groups: Vec<GroupSpec>,
    /// camera embedded in the rules file
    #[serde(default)]
    view: View,
    #[serde(default)]
    sources: Sources,
    rules: Vec<Spec>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Raw {
    List(Vec<Spec>),
    Document(Document),
}

pub struct Parsed {
    pub default: Option<String>,
    pub event_ttl_ms: Option<u64>,
    pub layout: HashMap<String, [f32; 2]>,
    pub groups: Vec<Group>,
    pub view: View,
    pub presets: BTreeMap<String, Vec<String>>,
    pub rules: Vec<Rule>,
}

/// A YAML list of rules or a `sources`/`rules` document (see `Spec`).
pub fn parse_with_sources(src: &str) -> Result<Parsed> {
    match serde_saphyr::from_str::<Raw>(src)? {
        Raw::List(specs) => Ok(Parsed {
            default: None,
            event_ttl_ms: None,
            layout: HashMap::new(),
            groups: vec![],
            view: View::default(),
            presets: BTreeMap::new(),
            rules: compile(specs)?,
        }),
        Raw::Document(doc) => Ok(Parsed {
            default: doc.default,
            event_ttl_ms: doc.event_ttl_ms,
            layout: doc.layout,
            groups: doc.groups.into_iter().map(GroupSpec::into_group).collect(),
            view: doc.view,
            presets: doc.sources.into_presets(),
            rules: compile(doc.rules)?,
        }),
    }
}

/// A bare YAML list of rules, without sources.
pub fn parse(src: &str) -> Result<Vec<Rule>> {
    Ok(parse_with_sources(src)?.rules)
}

fn compile(specs: Vec<Spec>) -> Result<Vec<Rule>> {
    let anchored = |re: &Option<String>| re.as_ref().map(|re| Regex::new(&format!("^(?:{re})$"))).transpose();
    let mut rules = vec![];
    for (n, s) in specs.into_iter().enumerate() {
        let ctx = || format!("rule {}", n + 1);
        if s.pod.is_none() && s.container.is_none() {
            bail!("rule {}: want pod or container", n + 1);
        }
        match (&s.to, s.mode) {
            (None, Mode::Text | Mode::BoldText) | (Some(_), Mode::Arrow | Mode::DotArrow) => {}
            (None, m) => bail!("rule {}: mode {m:?} needs `to`", n + 1),
            (Some(_), m) => bail!("rule {}: mode {m:?} goes under the container, drop `to`", n + 1),
        }
        rules.push(Rule {
            pod: anchored(&s.pod).with_context(ctx)?,
            container: anchored(&s.container).with_context(ctx)?,
            container_src: s.container,
            re: Regex::new(&s.line).with_context(ctx)?,
            to: s.to,
            label: s.label,
            mode: s.mode,
        });
    }
    Ok(rules)
}

/// Every container the rules name outright, sources then targets, in rule order: their boxes show
/// from the start. Regex containers (`agent-.*`) and `$1` targets show once a line names them.
pub fn names(rules: &[Rule]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for r in rules {
        // a plain container name (DNS label: letters, digits, `-`), not a regex like `agent-.*`
        let src = r.container_src.as_ref().filter(|c| c.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-'));
        let to = r.to.as_ref().filter(|t| !t.contains('$'));
        for n in [src, to].into_iter().flatten() {
            if !out.contains(n) {
                out.push(n.clone());
            }
        }
    }
    out
}

impl Rule {
    /// Whether this rule selects the pod/container pair; the log line is not considered.
    fn selects(&self, pod: &str, container: &str) -> bool {
        let matches = |re: &Option<Regex>, s| re.as_ref().is_none_or(|re| re.is_match(s));
        matches(&self.pod, pod) && matches(&self.container, container)
    }
}

/// Whether any rule selects this pod/container pair. Containers no rule selects are not streamed.
pub fn selects(rules: &[Rule], pod: &str, container: &str) -> bool {
    rules.iter().any(|r| r.selects(pod, container))
}

/// First matching rule wins.
pub fn apply(rules: &[Rule], pod: &str, container: &str, line: &str) -> Option<Event> {
    rules.iter().filter(|r| r.selects(pod, container)).find_map(|r| {
        let caps = r.re.captures(line)?;
        let expand = |tpl: &str| {
            let mut s = String::new();
            caps.expand(tpl, &mut s);
            s
        };
        Some(Event { from: container.into(), to: r.to.as_deref().map(expand), text: expand(&r.label), error: line.contains("ERROR"), mode: r.mode })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_lines() {
        let rules = parse(
            r#"
# c
- container: orders
  line: charging order (\d+) amount=(\d+)
  to: payments
  label: 'charge $$$2 for #$1' # quote values with ' #' or ': ', YAML reads them as comments or keys
  mode: dot-arrow
- container: orders
  line: stored
  label: ok
  mode: bold-text
"#,
        )
        .unwrap();
        let ev = apply(&rules, "orders-1", "orders", "INFO charging order 3 amount=21").unwrap();
        assert_eq!(ev, Event { from: "orders".into(), to: Some("payments".into()), text: "charge $21 for #3".into(), error: false, mode: Mode::DotArrow });
        let ev = apply(&rules, "orders-1", "orders", "order 3 stored").unwrap();
        assert_eq!((ev.to, ev.mode), (None, Mode::BoldText));
        assert!(apply(&rules, "gateway-1", "gateway", "order 3 stored").is_none());
        assert!(parse("- {container: a, line: b, to: c, label: d}").is_err(), "mode is required");
        assert!(parse("- {line: b, label: d, mode: text}").is_err(), "pod or container is required");
        assert!(parse("- {container: a, line: b, label: d, mode: arrow}").is_err(), "an arrow needs a target");
        assert!(parse("- {container: a, line: b, to: c, label: d, mode: text}").is_err(), "text goes under the container");
        assert!(parse("- {container: a, line: b, label: d, mode: text, colour: red}").is_err(), "typos are caught");
    }

    #[test]
    fn pod_and_container_selectors() {
        let rules = parse(
            r#"
- {pod: 'agent-.*', container: main, line: 'ask (\S+)', to: 'agent-$1', label: hi, mode: arrow}
- {pod: 'approval-.*', line: 'sent to (\S+)', to: $1, label: req, mode: arrow}
"#,
        )
        .unwrap();
        assert_eq!(apply(&rules, "agent-a-7f9", "main", "ask b").unwrap().from, "main", "boxes are containers");
        assert!(apply(&rules, "agent-a-7f9", "sidecar", "ask b").is_none(), "both selectors must match");
        assert!(apply(&rules, "xagent-a", "main", "ask b").is_none(), "pod regex is anchored");
        let ev = apply(&rules, "approval-1", "anything", "ERROR sent to agent-b").unwrap();
        assert_eq!((ev.to.as_deref(), ev.error), (Some("agent-b"), true));
    }

    #[test]
    fn selects_only_containers_a_rule_can_use() {
        let rules = parse(
            r#"
- {pod: 'agent-.*', container: main, line: x, to: b, label: l, mode: arrow}
- {pod: 'p-.*', line: x, to: c, label: l, mode: arrow}
- {container: dashboard, line: x, label: l, mode: text}
"#,
        )
        .unwrap();
        assert!(selects(&rules, "agent-a", "main"));
        assert!(!selects(&rules, "agent-a", "sidecar"), "both selectors must match");
        assert!(selects(&rules, "p-1", "anything"), "a pod-only rule takes every container in the pod");
        assert!(selects(&rules, "unrelated", "dashboard"));
        assert!(!selects(&rules, "unrelated", "consul"));
    }

    #[test]
    fn names_literal_containers_and_targets() {
        let rules = parse(
            r#"
- {container: fleet-controller, line: x, to: b, label: l, mode: arrow}
- {container: 'agent-.*', line: x, to: c, label: l, mode: arrow}
- {pod: p, line: 'x (\S+)', to: $1, label: l, mode: arrow}
- {container: new, line: x, label: l, mode: text}
"#,
        )
        .unwrap();
        assert_eq!(names(&rules), ["fleet-controller", "b", "c", "new"]);
    }

    #[test]
    fn groups_without_a_full_rect_get_a_default_area() {
        let parsed = parse_with_sources(
            r#"
groups:
  - name: empty
  - name: empty_list
    rect: []
  - name: position_only
    rect: [10, 20]
  - name: full
    rect: [1, 2, 3, 4]
rules: []
"#,
        )
        .unwrap();
        assert_eq!(parsed.groups[0].rect, [0.0, 0.0, 420.0, 300.0]);
        assert_eq!(parsed.groups[1].rect, [0.0, 0.0, 420.0, 300.0]);
        assert_eq!(parsed.groups[2].rect, [10.0, 20.0, 420.0, 300.0]);
        assert_eq!(parsed.groups[3].rect, [1.0, 2.0, 3.0, 4.0]);
    }

    #[test]
    fn reads_sources_from_a_rules_document() {
        let parsed = parse_with_sources(
            r#"
sources:
  - k8s:ctx/ns:dashboard=cell-1
  - docker:fleet-controller-zot=fleet-controller
rules:
  - {container: dashboard, line: x, label: l, mode: text}
"#,
        )
        .unwrap();
        assert_eq!(parsed.presets["default"], ["k8s:ctx/ns:dashboard=cell-1", "docker:fleet-controller-zot=fleet-controller"]);
        assert_eq!(parsed.rules.len(), 1);
    }

    #[test]
    fn reads_named_source_presets() {
        let parsed = parse_with_sources(
            r#"
default: noop-agents
event_ttl_ms: 750
layout:
  a: [1, 2]
groups:
  - {name: g, rect: [0, 0, 10, 10]}
view:
  pan: [3, 4]
  zoom: 1.5
sources:
  k8s-agents:
    - agents:kind-nextops-agent-*
  noop-agents:
    - docker-agents:nextops-agent-cell-
rules:
  - {container: a, line: x, label: l, mode: text}
"#,
        )
        .unwrap();
        assert_eq!(parsed.default.as_deref(), Some("noop-agents"));
        assert_eq!(parsed.event_ttl_ms, Some(750));
        assert_eq!(parsed.layout["a"], [1.0, 2.0]);
        assert_eq!(parsed.groups, [Group { name: "g".into(), rect: [0.0, 0.0, 10.0, 10.0] }]);
        assert_eq!(parsed.view, View { pan: [3.0, 4.0], zoom: 1.5 });
        assert_eq!(parsed.presets["k8s-agents"], ["agents:kind-nextops-agent-*"]);
        assert_eq!(parsed.presets["noop-agents"], ["docker-agents:nextops-agent-cell-"]);
    }

    #[test]
    fn fleet_rules_label_the_identity_of_a_deployment() {
        let rules = parse(include_str!("../rules/fleet-real.yml")).unwrap();
        let started = r#"{"level":"INFO","msg":"workflow started","pipeline_name":"bcm-vault-deploy-a8244068c2db","execution_id":"e20046e9-d021-4ec5-a0c9-61bba6058cd9","run_id":"01a22c32-ef08-7527-ac82-8fabd8518776"}"#;
        let ev = apply(&rules, "pipeline-service-1", "pipeline-service", started).unwrap();
        assert_eq!((ev.to.as_deref(), ev.text.as_str()), (Some("pipeline"), "bcm-vault@a8244068 wf e20046e9-d021"));

        let approved = r#"{"msg":"workflow received approval list","WorkflowID":"01a22c32-ef08-7527-ac82-8fabd8518776_35","pipeline_id":"bcm-vault-deploy-a8244068c2db","approvals":2}"#;
        let ev = apply(&rules, "approval-1", "approval", approved).unwrap();
        assert_eq!(ev.text, "bcm-vault@a8244068 2 approvals wf 01a22c32-ef08");

        let applied = r#"{"msg":"resource applied","target":"cell-ce8c33c3a708f2a1","resource":"fluxbundle/flux-system/bcm-vault"}"#;
        let ev = apply(&rules, "deployment-1", "deployment", applied).unwrap();
        assert_eq!(ev.text, "bcm-vault ce8c33 applied");

        let agent = "nextops-agent-cell-ce8c33c3a708f2a1";
        let signed = r#"{"msg":"noop: signed bundle is in the registry","agent":"cell-ce8c33c3a708f2a1","specification_hash":"sha256:b2ca5c3f97d78f63","digest":"sha256:71663033a1a2031b"}"#;
        let ev = apply(&rules, agent, agent, signed).unwrap();
        assert_eq!(ev.text, "spec b2ca5c3f = 71663033");

        let approve = r#"{"msg":"request completed","method":"POST","path":"/api/approvals/2d4eb82b-1169-458d-936e-313079398154/approve","status":204}"#;
        let ev = apply(&rules, agent, agent, approve).unwrap();
        assert_eq!(ev.text, "approved 2d4eb82b");
    }
}
