pub mod player;
pub mod record;
pub mod rules;

use anyhow::{Context, bail};
use futures::{AsyncBufReadExt, TryStreamExt};
use k8s_openapi::api::core::v1::Pod;
use kube::api::{Api, ListParams, LogParams};
use regex::Regex;
use rules::{Event, Mode, Rule, View};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, mpsc};

pub enum Msg {
    /// a container whose logs are being read
    Container(String),
    /// a raw log line, `ts` in unix ms; `container` is the real container a rule matches, `app` is
    /// the box name (a source may rename it, e.g. dashboard -> cell-2cdb4c)
    Line { ts: u64, pod: String, container: String, app: String, line: String },
}

/// One live K8s log source. `container` limits it to one container and `box_name` renames that
/// container's box; without `container` every container a rule selects is watched.
#[derive(Clone, Debug)]
pub struct K8sSource {
    pub context: Option<String>,
    pub namespace: String,
    pub container: Option<String>,
    pub box_name: Option<String>,
}

#[derive(Clone, Debug)]
pub struct DockerSource {
    pub container: String,
    pub box_name: String,
}

#[derive(Clone, Debug)]
pub enum Source {
    K8s(K8sSource),
    Docker(DockerSource),
    /// Every kube context matching a `*` pattern each becomes a dashboard cell, numbered 1..N.
    Agents { pattern: String },
    /// Every Docker container prefixed with this and ending in a hex cell id becomes `cell-1..N`.
    DockerAgents { prefix: String },
}

impl Source {
    /// Label for the recording file and the default context rectangle.
    pub fn label(&self) -> String {
        match self {
            Source::K8s(s) => s.box_name.clone().unwrap_or_else(|| s.namespace.clone()),
            Source::Docker(s) => s.box_name.clone(),
            Source::Agents { pattern } => pattern.clone(),
            Source::DockerAgents { prefix } => prefix.clone(),
        }
    }
}

fn matches_pattern(pattern: &str, name: &str) -> bool {
    match pattern.split_once('*') {
        Some((prefix, suffix)) => name.starts_with(prefix) && name.ends_with(suffix),
        None => name == pattern,
    }
}

/// Expand `agents:<pattern>` into one K8s dashboard source per matching kube context, in name order.
/// `kind-nextops-agent-cell-<id>` maps to namespace `nextops-agent-cell-<id>`, container `dashboard`,
/// box `cell-1`, `cell-2`, ...
fn expand_sources(sources: Vec<Source>) -> anyhow::Result<Vec<Source>> {
    let mut out = vec![];
    for source in sources {
        match source {
            Source::Agents { pattern } => {
                let mut contexts: Vec<String> = kube::config::Kubeconfig::read()?
                    .contexts
                    .into_iter()
                    .map(|c| c.name)
                    .filter(|name| matches_pattern(&pattern, name))
                    .collect();
                contexts.sort();
                if contexts.is_empty() {
                    bail!("no kube contexts match {pattern:?}");
                }
                for (i, context) in contexts.into_iter().enumerate() {
                    let namespace = context.strip_prefix("kind-").unwrap_or(&context).to_string();
                    out.push(Source::K8s(K8sSource {
                        context: Some(context),
                        namespace,
                        container: Some("dashboard".into()),
                        box_name: Some(format!("cell-{}", i + 1)),
                    }));
                }
            }
            Source::DockerAgents { prefix } => {
                let output = Command::new("docker").args(["ps", "--format", "{{.Names}}\t{{.CreatedAt}}"]).output()?;
                if !output.status.success() {
                    bail!("docker ps failed: {}", String::from_utf8_lossy(&output.stderr).trim());
                }
                let mut agents: Vec<(String, String)> = String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .filter_map(|line| {
                        let (name, created) = line.split_once('\t')?;
                        name.strip_prefix(&prefix)
                            .is_some_and(|id| !id.is_empty() && id.chars().all(|c| c.is_ascii_hexdigit()))
                            .then(|| (name.to_string(), created.to_string()))
                    })
                    .collect();
                agents.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
                if agents.is_empty() {
                    bail!("no docker containers match {prefix:?} with a hex cell id");
                }
                for (i, (container, _)) in agents.into_iter().enumerate() {
                    out.push(Source::Docker(DockerSource { container, box_name: format!("cell-{}", i + 1) }));
                }
            }
            other => out.push(other),
        }
    }
    Ok(out)
}

/// `k8s:<context>/<namespace>[:<container>][=<box>]`, `docker:<container>[=<box>]`,
/// `agents:<context-pattern>`, `docker-agents:<container-prefix>`, or a bare namespace (current
/// context, all rule-selected containers).
pub fn parse_source(spec: &str) -> anyhow::Result<Source> {
    if let Some(prefix) = spec.strip_prefix("docker-agents:") {
        if prefix.is_empty() {
            bail!("source {spec:?}: docker-agents prefix is empty");
        }
        return Ok(Source::DockerAgents { prefix: prefix.into() });
    }
    if let Some(pattern) = spec.strip_prefix("agents:") {
        if pattern.is_empty() {
            bail!("source {spec:?}: agents pattern is empty");
        }
        return Ok(Source::Agents { pattern: pattern.into() });
    }
    if let Some(rest) = spec.strip_prefix("docker:") {
        let (container, box_name) = match rest.split_once('=') {
            Some((c, b)) => (c, b.to_string()),
            None => (rest, rest.to_string()),
        };
        if container.is_empty() {
            bail!("source {spec:?}: docker container is empty");
        }
        return Ok(Source::Docker(DockerSource { container: container.into(), box_name }));
    }
    let rest = spec.strip_prefix("k8s:").unwrap_or(spec);
    let (target, box_name) = match rest.split_once('=') {
        Some((t, b)) => (t, Some(b.to_string())),
        None => (rest, None),
    };
    let (context, namespace) = match target.rsplit_once('/') {
        Some((c, n)) => (Some(c.to_string()), n),
        None => (None, target),
    };
    let (namespace, container) = match namespace.split_once(':') {
        Some((n, c)) => (n, Some(c.to_string())),
        None => (namespace, None),
    };
    if namespace.is_empty() {
        bail!("source {spec:?}: namespace is empty");
    }
    if box_name.is_some() && container.is_none() {
        bail!("source {spec:?}: a box name needs an explicit container");
    }
    Ok(Source::K8s(K8sSource {
        context,
        namespace: namespace.into(),
        container,
        box_name,
    }))
}

pub struct LogLine {
    pub ts: u64,
    pub app: String,
    pub text: String,
    /// a rule turned it into an event
    pub matched: bool,
}

pub type Pt = [f32; 2];

pub const CONTAINER_HEIGHT: f32 = 60.0;
pub const CONTAINER_MIN_WIDTH: f32 = 90.0;
/// Service name size; also drives the box width so long names never overflow.
pub const CONTAINER_TEXT_SIZE: f32 = 18.0;
/// Node box size for its label. The UI font is monospace; 0.6em per character plus padding keeps
/// long names like `state-management-service` inside their rectangle and lets short names shrink.
pub fn container_size(name: &str) -> Pt {
    let text = name.chars().count() as f32 * CONTAINER_TEXT_SIZE * 0.6;
    [(text + 24.0).max(CONTAINER_MIN_WIDTH), CONTAINER_HEIGHT]
}
pub const GROUP_HANDLE: f32 = 14.0;
const GROUP_MIN: Pt = [160.0, 90.0];
const DEFAULT_EVENT_TTL_MS: u64 = 1500;
/// vertical distance between labels that share an anchor
const LABEL_LINE: f32 = 18.0;

/// A labelled transparent rectangle for a k8s context or any other grouping.
pub use rules::Group;

/// Flat drawing primitives, so each GUI backend only paints.
#[derive(Default)]
pub struct Scene {
    /// x, y, width, height; drawn behind everything else
    pub groups: Vec<Group>,
    /// box center, app name
    pub boxes: Vec<(Pt, String)>,
    /// from, to (already clipped to box edges), active, dotted
    pub arrows: Vec<(Pt, Pt, bool, bool)>,
    pub labels: Vec<Label>,
}

pub struct Label {
    pub at: Pt,
    /// true: `at` is the label's top-center, false: its bottom-center
    pub below: bool,
    pub text: String,
    /// from an ERROR line
    pub error: bool,
    pub bold: bool,
    pub alpha: f32,
}

/// Everything seen so far, kept in time order so any moment can be redrawn (seeking is just a different `now`).
// shortcut: whole history lives in memory; fine for hours of logs, page from the recording file if it grows past that
#[derive(Default)]
pub struct State {
    rules: Arc<Vec<Rule>>,
    apps: Vec<String>,
    /// from, to, first time seen, dotted (the mode of the rule that drew it first)
    edges: Vec<(String, String, u64, bool)>,
    lines: Vec<LogLine>,
    events: Vec<(u64, Event)>,
    /// box centers placed by hand, persisted to `config_path`
    pinned: HashMap<String, Pt>,
    config_path: PathBuf,
    groups: Vec<Group>,
    /// boxes as last laid out, for hit-testing
    placed: Vec<(Pt, String)>,
    /// rules-file override; None uses DEFAULT_EVENT_TTL_MS
    event_ttl_ms: Option<u64>,
    view: View,
}

/// Managed block rewritten when a box, group or camera changes.
const SETTINGS_START: &str = "# >>> k8s-viz settings";
const SETTINGS_END: &str = "# <<< k8s-viz settings";

fn yaml_num(v: f32) -> String {
    let s = format!("{v}");
    if s.contains('.') || s.contains('e') { s } else { format!("{s}.0") }
}

/// Replaces the text between the managed markers; appends a block when the markers are absent.
fn replace_settings(text: &str, block: &str) -> String {
    let Some(start) = text.find(SETTINGS_START) else {
        return format!("{text}\n{SETTINGS_START}\n{block}{SETTINGS_END}\n");
    };
    let Some(end) = text[start..].find(SETTINGS_END).map(|i| start + i) else {
        return format!("{text}\n{SETTINGS_START}\n{block}{SETTINGS_END}\n");
    };
    let after_start_line = text[start..].find('\n').map(|i| start + i + 1).unwrap_or(text.len());
    format!("{}{}{}", &text[..after_start_line], block, &text[end..])
}

impl State {
    /// Starts with defaults; the caller seeds the rules-file layout/groups/view with `load_with`.
    pub fn load(path: PathBuf, rules: Arc<Vec<Rule>>) -> anyhow::Result<Self> {
        Self::load_with(path, rules, HashMap::new(), vec![], View::default())
    }

    /// Seeds the initial layout/groups/view from the rules file. All later saves rewrite the
    /// managed block in that same file, so there are no sidecar JSON files.
    pub fn load_with(
        path: PathBuf,
        rules: Arc<Vec<Rule>>,
        layout: HashMap<String, Pt>,
        groups: Vec<Group>,
        view: View,
    ) -> anyhow::Result<Self> {
        let mut s = State {
            rules,
            pinned: layout,
            config_path: path,
            groups,
            view,
            ..Default::default()
        };
        for n in rules::names(&s.rules) {
            s.add_app(&n);
        }
        Ok(s)
    }

    pub fn groups(&self) -> &[Group] {
        &self.groups
    }

    /// How long event labels stay, from the rules file (`event_ttl_ms`).
    pub fn set_event_ttl_ms(&mut self, ms: Option<u64>) {
        self.event_ttl_ms = ms;
    }

    /// Saved pan/zoom, clamped to the same range as the zoom controls.
    pub fn camera(&self) -> (Pt, f32) {
        let z = self.view.zoom;
        (self.view.pan, if z.is_finite() { z.clamp(0.25, 4.0) } else { 1.0 })
    }

    /// Remembers the camera in the rules file's managed block; a failed write only logs.
    pub fn save_camera(&mut self, pan: Pt, zoom: f32) {
        if self.view.pan == pan && self.view.zoom == zoom {
            return;
        }
        self.view = View { pan, zoom };
        if let Err(e) = self.save() {
            eprintln!("saving settings: {e:#}");
        }
    }

    fn ttl_ms(&self) -> u64 {
        self.event_ttl_ms.unwrap_or(DEFAULT_EVENT_TTL_MS)
    }

    /// A group under `p`, and whether `p` is on its resize handle.
    pub fn group_hit(&self, p: Pt) -> Option<(usize, bool)> {
        self.groups.iter().enumerate().rev().find_map(|(i, g)| {
            let [x, y, w, h] = g.rect;
            let inside = p[0] >= x && p[0] <= x + w && p[1] >= y && p[1] <= y + h;
            if !inside {
                return None;
            }
            let resize = p[0] >= x + w - GROUP_HANDLE && p[1] >= y + h - GROUP_HANDLE;
            Some((i, resize))
        })
    }

    pub fn place_group(&mut self, i: usize, pos: Pt) {
        if let Some(g) = self.groups.get_mut(i) {
            g.rect[0] = pos[0];
            g.rect[1] = pos[1];
        }
    }

    pub fn resize_group(&mut self, i: usize, size: Pt) {
        if let Some(g) = self.groups.get_mut(i) {
            g.rect[2] = size[0].max(GROUP_MIN[0]);
            g.rect[3] = size[1].max(GROUP_MIN[1]);
        }
    }

    /// One default rectangle per source when no groups file exists yet.
    pub fn auto_groups(&mut self, names: &[String]) {
        if !self.groups.is_empty() {
            return;
        }
        let (w, h) = (420.0, 300.0);
        for (i, name) in names.iter().enumerate() {
            let x = 30.0 + (i % 3) as f32 * (w + 20.0);
            let y = 30.0 + (i / 3) as f32 * (h + 20.0);
            self.groups.push(Group { name: name.clone(), rect: [x, y, w, h] });
        }
    }

    /// The app whose box contains `p`, and `p` relative to that box's center.
    pub fn hit(&self, p: Pt) -> Option<(String, Pt)> {
        self.placed.iter().rev().find_map(|(c, a)| {
            let d = [p[0] - c[0], p[1] - c[1]];
            let [w, h] = container_size(a);
            (d[0].abs() <= w / 2.0 && d[1].abs() <= h / 2.0).then(|| (a.clone(), d))
        })
    }

    pub fn place(&mut self, app: &str, center: Pt) {
        self.pinned.insert(app.into(), center);
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let text = std::fs::read_to_string(&self.config_path)
            .with_context(|| format!("reading {}", self.config_path.display()))?;
        let new = replace_settings(&text, &self.settings_yaml());
        std::fs::write(&self.config_path, new)
            .with_context(|| format!("writing {}", self.config_path.display()))?;
        Ok(())
    }

    fn settings_yaml(&self) -> String {
        let mut out =
            String::from("# Box centers, group rectangles and camera; rewritten on drag/resize/zoom.\n");
        if self.pinned.is_empty() {
            out.push_str("layout: {}\n");
        } else {
            out.push_str("layout:\n");
            let mut names: Vec<&String> = self.pinned.keys().collect();
            names.sort();
            for name in names {
                let [x, y] = self.pinned[name];
                out.push_str(&format!(
                    "  {}: [{}, {}]\n",
                    serde_json::to_string(name).unwrap(),
                    yaml_num(x),
                    yaml_num(y)
                ));
            }
        }
        if self.groups.is_empty() {
            out.push_str("groups: []\n");
        } else {
            out.push_str("groups:\n");
            for g in &self.groups {
                let [x, y, w, h] = g.rect;
                out.push_str(&format!(
                    "  - name: {}\n    rect: [{}, {}, {}, {}]\n",
                    serde_json::to_string(&g.name).unwrap(),
                    yaml_num(x),
                    yaml_num(y),
                    yaml_num(w),
                    yaml_num(h)
                ));
            }
        }
        out.push_str(&format!(
            "view:\n  pan: [{}, {}]\n  zoom: {}\n",
            yaml_num(self.view.pan[0]),
            yaml_num(self.view.pan[1]),
            yaml_num(self.view.zoom)
        ));
        out
    }

    fn add_app(&mut self, a: &str) {
        if !self.apps.iter().any(|x| x == a) {
            self.apps.push(a.into());
        }
    }

    pub fn apply(&mut self, msg: Msg) {
        let (ts, pod, container, app, line) = match msg {
            Msg::Container(a) => return self.add_app(&a),
            Msg::Line { ts, pod, container, app, line } => (ts, pod, container, app, line),
        };
        self.add_app(&app);
        let mut ev = rules::apply(&self.rules, &pod, &container, &line);
        if let Some(e) = &mut ev {
            e.from = app.clone();
        }
        // streams from different pods can arrive slightly out of order
        let i = self.lines.partition_point(|l| l.ts <= ts);
        self.lines.insert(i, LogLine { ts, app, text: line, matched: ev.is_some() });
        let Some(ev) = ev else { return };
        if let Some(to) = &ev.to {
            self.add_app(to);
            match self.edges.iter_mut().find(|(a, b, ..)| *a == ev.from && b == to) {
                Some(e) => e.2 = e.2.min(ts),
                None => self.edges.push((ev.from.clone(), to.clone(), ts, ev.mode == Mode::DotArrow)),
            }
        }
        let i = self.events.partition_point(|(t, _)| *t <= ts);
        self.events.insert(i, (ts, ev));
    }

    /// Time of the first log line.
    pub fn first_ts(&self) -> Option<u64> {
        Some(self.lines.first()?.ts)
    }

    /// Up to `n` log lines at or before `now`, oldest first.
    pub fn lines_before(&self, now: u64, n: usize) -> &[LogLine] {
        let end = self.lines.partition_point(|l| l.ts <= now);
        &self.lines[end.saturating_sub(n)..end]
    }

    /// Matching lines at or before `now`, newest first, skipping `skip` matches, up to `take`.
    /// The result is reversed so it reads oldest first.
    pub fn filtered_lines_before(
        &self,
        now: u64,
        filter: Option<&Regex>,
        skip: usize,
        take: usize,
    ) -> Vec<&LogLine> {
        let end = self.lines.partition_point(|l| l.ts <= now);
        let mut out: Vec<&LogLine> = self.lines[..end]
            .iter()
            .rev()
            .filter(|l| filter.is_none_or(|re| re.is_match(&l.text)))
            .skip(skip)
            .take(take)
            .collect();
        out.reverse();
        out
    }

    /// Number of lines matching `filter` at or before `now`, for clamping the log scroll.
    pub fn matching_lines_before(&self, now: u64, filter: Option<&Regex>) -> usize {
        let end = self.lines.partition_point(|l| l.ts <= now);
        self.lines[..end]
            .iter()
            .filter(|l| filter.is_none_or(|re| re.is_match(&l.text)))
            .count()
    }

    /// Event times, with whether each came from an ERROR line (for timeline marks).
    pub fn event_marks(&self) -> impl Iterator<Item = (u64, bool)> + '_ {
        self.events.iter().map(|(t, e)| (*t, e.error))
    }

    /// Sideways shift for edge a->b (unit direction `d`) when b->a also exists, so the two arrows don't overlap.
    fn side(&self, a: &str, b: &str, d: Pt) -> Pt {
        let twin = self.edges.iter().any(|(x, y, ..)| x == b && y == a);
        if twin {
            [-d[1] * 8.0, d[0] * 8.0]
        } else {
            [0.0, 0.0]
        }
    }

    /// The picture at time `now` (unix ms): hand-placed boxes where they were put, the rest on a circle
    /// inside a `w`x`h` area; arrows seen by `now`; labels of events from the last few seconds before `now`.
    pub fn scene(&mut self, w: f32, h: f32, now: u64) -> Scene {
        let end = self.events.partition_point(|(t, _)| *t <= now);
        let ttl = self.ttl_ms();
        let start = self.events.partition_point(|(t, _)| *t + ttl <= now);
        let bubbles = &self.events[start..end];
        let max_w = self.apps.iter().map(|a| container_size(a)[0]).fold(CONTAINER_MIN_WIDTH, f32::max);
        let radius = (w.min(h) / 2.0 - max_w).max(50.0);
        let n = self.apps.len().max(1) as f32;
        let pos = |a: &str| {
            if let Some(p) = self.pinned.get(a) {
                return *p;
            }
            let i = self.apps.iter().position(|x| x == a).unwrap_or(0) as f32;
            let t = std::f32::consts::TAU * i / n - std::f32::consts::FRAC_PI_2;
            [w / 2.0 + radius * t.cos(), h / 2.0 + radius * t.sin()]
        };
        let mut s = Scene {
            groups: self.groups.clone(),
            boxes: self.apps.iter().map(|a| (pos(a), a.clone())).collect(),
            ..Default::default()
        };
        self.placed = s.boxes.clone();
        for (a, b, _, dotted) in self.edges.iter().filter(|e| e.2 <= now) {
            let active = bubbles.iter().any(|(_, ev)| &ev.from == a && ev.to.as_ref() == Some(b));
            let (pa, pb) = (pos(a), pos(b));
            let d = dir(pa, pb);
            // distance from each box center to its border along d, so arrows start/end at the edge
            let pad = |name: &str| {
                let [bw, bh] = container_size(name);
                (bw / 2.0 / d[0].abs()).min(bh / 2.0 / d[1].abs()) + 4.0
            };
            let (pa_pad, pb_pad) = (pad(a), pad(b));
            let o = self.side(a, b, d);
            s.arrows.push((
                [pa[0] + d[0] * pa_pad + o[0], pa[1] + d[1] * pa_pad + o[1]],
                [pb[0] - d[0] * pb_pad + o[0], pb[1] - d[1] * pb_pad + o[1]],
                active,
                *dotted,
            ));
        }
        // Labels from fast successive events share an anchor; stack them so they don't draw on top
        // of each other. The lane is counted per box (text) or per arrow (from, to).
        let mut lanes: HashMap<(String, Option<String>), usize> = HashMap::new();
        for (ts, ev) in bubbles {
            let age = (now - ts) as f32 / 1000.0;
            let p = pos(&ev.from);
            let lane = {
                let n = lanes.entry((ev.from.clone(), ev.to.clone())).or_default();
                let lane = *n as f32;
                *n += 1;
                lane
            };
            let (at, below) = match &ev.to {
                Some(to) => {
                    let q = pos(to);
                    let o = self.side(&ev.from, to, dir(p, q));
                    // label sits on the arrow's own side, so a reply's label doesn't cover the request's
                    let below = o[1] > 0.0;
                    (
                        [
                            (p[0] + q[0]) / 2.0 + o[0] * 2.0,
                            (p[1] + q[1]) / 2.0
                                + o[1] * 2.0
                                + if below {
                                    4.0 + lane * LABEL_LINE
                                } else {
                                    -10.0 - lane * LABEL_LINE
                                },
                        ],
                        below,
                    )
                }
                None => ([p[0], p[1] + CONTAINER_HEIGHT / 2.0 + 4.0 + lane * LABEL_LINE], true),
            };
            s.labels.push(Label {
                at,
                below,
                text: ev.text.clone(),
                error: ev.error,
                bold: ev.mode == Mode::BoldText,
                alpha: 1.0 - age * 1000.0 / ttl as f32,
            });
        }
        s
    }
}

/// Unit vector from `p` toward `q`.
fn dir(p: Pt, q: Pt) -> Pt {
    let len = ((q[0] - p[0]).powi(2) + (q[1] - p[1]).powi(2)).sqrt().max(1e-3);
    [(q[0] - p[0]) / len, (q[1] - p[1]) / len]
}

/// `<rules.yaml>` uses the `sources:` list embedded in the rules file. A positional namespace
/// overrides it; `<recording.tsv> <rules.yaml>` replays instead. Specs are:
///   k8s:<context>/<namespace>[:<container>][=<box>]
///   docker:<container>[=<box>]
///   agents:<context-pattern>          (one cell-N box per matching context)
/// The returned state remembers box positions, groups and camera in the rules file's managed
/// `layout:`/`groups:`/`view:` block.
pub fn start() -> anyhow::Result<(mpsc::Receiver<Msg>, State, Option<(u64, u64)>)> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut preset = None;
    let mut positional = vec![];
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        if arg == "--preset" || arg == "-p" {
            preset = Some(it.next().context("--preset needs a value")?);
        } else {
            positional.push(arg);
        }
    }
    let (base, rules_path) = match positional.as_slice() {
        [rules] => (None, rules.clone()),
        [src, rules] => (Some(src.clone()), rules.clone()),
        _ => bail!("usage: <bin> <namespace or recording.tsv> <rules.yaml> [--preset NAME]\n       <bin> <rules.yaml> [--preset NAME]"),
    };
    let parsed = rules::parse_with_sources(&std::fs::read_to_string(&rules_path)?)?;
    let rules = Arc::new(parsed.rules);
    if let Some(base) = &base
        && base.ends_with(".tsv")
    {
        let mut state = State::load_with(
            PathBuf::from(&rules_path),
            rules,
            parsed.layout,
            parsed.groups,
            parsed.view,
        )?;
        state.set_event_ttl_ms(parsed.event_ttl_ms);
        let (tx, rx) = mpsc::channel();
        let first = replay(&std::fs::read_to_string(base)?, record::now_ms(), &tx)?;
        return Ok((rx, state, first));
    }
    let sources = match base {
        Some(base) => vec![parse_source(&base)?],
        None => {
            let name = preset
                .or(parsed.default)
                .or_else(|| parsed.presets.keys().next().cloned())
                .context("rules file has no source presets")?;
            let list = parsed.presets.get(&name).with_context(|| {
                format!("no source preset {name:?}; available: {}", parsed.presets.keys().cloned().collect::<Vec<_>>().join(", "))
            })?;
            list.iter().map(|s| parse_source(s)).collect::<anyhow::Result<Vec<_>>>()?
        }
    };
    let sources = expand_sources(sources)?;
    if sources.is_empty() {
        bail!("no log source: add `sources:` to the rules file");
    }
    let watch_rules = rules.clone();
    let mut state = State::load_with(
        PathBuf::from(&rules_path),
        rules,
        parsed.layout,
        parsed.groups,
        parsed.view,
    )?;
    state.set_event_ttl_ms(parsed.event_ttl_ms);
    let needs_groups = state.groups().is_empty();
    state.auto_groups(&sources.iter().map(Source::label).collect::<Vec<_>>());
    if needs_groups
        && let Err(e) = state.save()
    {
        eprintln!("saving settings: {e:#}");
    }
    let (tx, rx) = mpsc::channel();
    let rec_name = if sources.len() == 1 { sources[0].label() } else { "multi".into() };
    let (rec, rec_path) = record::recorder(&sanitize(&rec_name))?;
    eprintln!("recording to {rec_path}");
    let k8s: Vec<K8sSource> = sources
        .iter()
        .filter_map(|s| match s {
            Source::K8s(k) => Some(k.clone()),
            Source::Docker(_) | Source::Agents { .. } | Source::DockerAgents { .. } => None,
        })
        .collect();
    if !k8s.is_empty() {
        let (rec, tx) = (rec.clone(), tx.clone());
        let rt = tokio::runtime::Runtime::new()?;
        std::thread::spawn(move || {
            rt.block_on(async {
                for src in k8s {
                    let (rec, tx, rules) = (rec.clone(), tx.clone(), watch_rules.clone());
                    tokio::spawn(async move {
                        if let Err(e) = watch_k8s(src, rec, tx, rules).await {
                            eprintln!("k8s: {e:#}");
                        }
                    });
                }
                std::future::pending::<()>().await // keep the runtime alive for the log tasks
            })
        });
    }
    for src in sources.iter().filter_map(|s| match s {
        Source::Docker(d) => Some(d.clone()),
        Source::K8s(_) | Source::Agents { .. } | Source::DockerAgents { .. } => None,
    }) {
        let (rec, tx) = (rec.clone(), tx.clone());
        std::thread::spawn(move || {
            if let Err(e) = watch_docker(src, rec, tx) {
                eprintln!("docker: {e:#}");
            }
        });
    }
    Ok((rx, state, None))
}

fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect()
}

/// Sends every row of a recording at once, shifted so its last line happened at `now`: the whole
/// recording is history to scrub or play, and the app runs as it does live. A renamed box is
/// recorded as `<container>@<box>` in the container column; old rows have just `<container>`.
/// Returns the shifted timestamp of the first row, so replay can open at the start.
/// Returns the shifted first and last timestamps, so replay has a fixed timeline span.
fn replay(tsv: &str, now: u64, tx: &mpsc::Sender<Msg>) -> anyhow::Result<Option<(u64, u64)>> {
    let mut rows = vec![];
    for (n, row) in tsv.lines().enumerate() {
        let mut f = row.splitn(4, '\t');
        let (Some(ts), Some(pod), Some(name), Some(line)) = (
            f.next().and_then(|t| t.parse::<u64>().ok()),
            f.next(),
            f.next(),
            f.next(),
        ) else {
            anyhow::bail!("recording line {}: want <unix ms>\\t<pod>\\t<container>\\t<line>", n + 1)
        };
        let (container, app) = name.split_once('@').unwrap_or((name, name));
        rows.push((ts, pod, container, app, line));
    }
    let first = rows.iter().map(|r| r.0).min();
    let last = rows.iter().map(|r| r.0).max();
    let shift = now.saturating_sub(last.unwrap_or(now));
    for (ts, pod, container, app, line) in rows {
        tx.send(Msg::Line {
            ts: ts + shift,
            pod: pod.into(),
            container: container.into(),
            app: app.into(),
            line: line.into(),
        })?;
    }
    Ok(first.zip(last).map(|(a, b)| (a + shift, b + shift)))
}

/// One log stream per container a rule selects, named by the container. A source may limit the
/// watch to one container and rename its box. Everything else in the namespace is ignored.
async fn watch_k8s(
    src: K8sSource,
    rec: record::Recorder,
    tx: mpsc::Sender<Msg>,
    rules: Arc<Vec<Rule>>,
) -> anyhow::Result<()> {
    let config = match &src.context {
        Some(context) => {
            kube::Config::from_kubeconfig(&kube::config::KubeConfigOptions {
                context: Some(context.clone()),
                ..Default::default()
            })
            .await?
        }
        None => kube::Config::infer().await?,
    };
    let pods: Api<Pod> = Api::namespaced(kube::Client::try_from(config)?, &src.namespace);
    if let Some(c) = &src.container {
        tx.send(Msg::Container(src.box_name.clone().unwrap_or_else(|| c.clone())))?;
    }
    // shortcut: pods listed once at startup, restarted/new pods are missed; use kube::runtime::watcher when needed
    for pod in pods.list(&ListParams::default()).await? {
        let (Some(name), Some(spec)) = (pod.metadata.name, pod.spec) else {
            continue;
        };
        for c in spec.containers.into_iter().map(|c| c.name) {
            if let Some(want) = &src.container {
                if &c != want {
                    continue;
                }
            } else if !rules::selects(&rules, &name, &c) {
                continue;
            }
            let app = src.box_name.clone().unwrap_or_else(|| c.clone());
            tx.send(Msg::Container(app.clone()))?;
            let (pods, rec, tx, name) = (pods.clone(), rec.clone(), tx.clone(), name.clone());
            let lp = LogParams {
                container: Some(c.clone()),
                follow: true,
                tail_lines: Some(0),
                ..Default::default()
            };
            tokio::spawn(async move {
                let res: anyhow::Result<()> = async {
                    let mut lines = pods.log_stream(&name, &lp).await?.lines();
                    while let Some(line) = lines.try_next().await? {
                        let ts = record::record(&rec, &name, &c, &app, &line);
                        tx.send(Msg::Line {
                            ts,
                            pod: name.clone(),
                            container: c.clone(),
                            app: app.clone(),
                            line,
                        })?;
                    }
                    Ok(())
                }
                .await;
                eprintln!("log stream {name}/{c} as {app} ended: {res:?}");
            });
        }
    }
    Ok(())
}

/// `docker logs --follow --tail=0` from a local container; both stdout and stderr are log lines.
fn watch_docker(src: DockerSource, rec: record::Recorder, tx: mpsc::Sender<Msg>) -> anyhow::Result<()> {
    tx.send(Msg::Container(src.box_name.clone()))?;
    let mut child = Command::new("docker")
        .args(["logs", "--follow", "--tail=0", &src.container])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("docker logs {}", src.container))?;
    let stdout = child.stdout.take().context("docker stdout")?;
    let stderr = child.stderr.take();
    let (rec2, tx2, container2, box2) = (rec.clone(), tx.clone(), src.container.clone(), src.box_name.clone());
    let err_thread = stderr.map(|stderr| {
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                docker_line(&rec2, &tx2, &container2, &box2, &line);
            }
        })
    });
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        docker_line(&rec, &tx, &src.container, &src.box_name, &line);
    }
    if let Some(t) = err_thread {
        let _ = t.join();
    }
    let status = child.wait()?;
    eprintln!("docker log stream {}/{} ended: {status}", src.container, src.box_name);
    Ok(())
}

fn docker_line(rec: &record::Recorder, tx: &mpsc::Sender<Msg>, container: &str, app: &str, line: &str) {
    let ts = record::record(rec, container, container, app, line);
    let _ = tx.send(Msg::Line {
        ts,
        pod: container.into(),
        container: container.into(),
        app: app.into(),
        line: line.into(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_config(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("k8s-viz-{name}-{}.yml", std::process::id()));
        std::fs::write(
            &path,
            "# >>> k8s-viz settings\nlayout: {}\ngroups: []\nview:\n  pan: [0.0, 0.0]\n  zoom: 1.0\n# <<< k8s-viz settings\nrules: []\n",
        )
        .unwrap();
        path
    }

    fn reload(path: &PathBuf) -> State {
        let text = std::fs::read_to_string(path).unwrap();
        let parsed = rules::parse_with_sources(&text).unwrap();
        State::load_with(
            path.clone(),
            Arc::new(parsed.rules),
            parsed.layout,
            parsed.groups,
            parsed.view,
        )
        .unwrap()
    }

    #[test]
    fn drag_and_persist() {
        let path = temp_config("test");
        let mut s = State::load(path.clone(), Default::default()).unwrap();
        s.apply(Msg::Container("a".into()));
        let c = s.scene(800.0, 600.0, 0).boxes[0].0;
        assert_eq!(s.hit([c[0] + 10.0, c[1]]), Some(("a".into(), [10.0, 0.0])));
        assert_eq!(s.hit([c[0] + container_size("a")[0], c[1]]), None);
        s.place("a", [100.0, 50.0]);
        s.save().unwrap();
        let mut s2 = reload(&path);
        s2.apply(Msg::Container("a".into()));
        assert_eq!(s2.scene(800.0, 600.0, 0).boxes[0].0, [100.0, 50.0]);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn parses_live_sources() {
        match parse_source("nop-management").unwrap() {
            Source::K8s(s) => {
                assert_eq!((s.context, s.namespace.as_str(), s.container), (None, "nop-management", None));
            }
            _ => panic!("namespace is not k8s"),
        }
        match parse_source("k8s:kind-cell/nextops-agent-cell-cell:dashboard=cell-2cdb4c").unwrap() {
            Source::K8s(s) => {
                assert_eq!(s.context.as_deref(), Some("kind-cell"));
                assert_eq!(s.namespace, "nextops-agent-cell-cell");
                assert_eq!(s.container.as_deref(), Some("dashboard"));
                assert_eq!(s.box_name.as_deref(), Some("cell-2cdb4c"));
            }
            _ => panic!("k8s is not k8s"),
        }
        match parse_source("docker:fleet-controller-zot=fleet-controller").unwrap() {
            Source::Docker(s) => {
                assert_eq!(s.container, "fleet-controller-zot");
                assert_eq!(s.box_name, "fleet-controller");
            }
            _ => panic!("docker is not docker"),
        }
        match parse_source("agents:kind-nextops-agent-*").unwrap() {
            Source::Agents { pattern } => assert_eq!(pattern, "kind-nextops-agent-*"),
            _ => panic!("agents is not an agent pattern"),
        }
        match parse_source("docker-agents:nextops-agent-cell-").unwrap() {
            Source::DockerAgents { prefix } => assert_eq!(prefix, "nextops-agent-cell-"),
            _ => panic!("docker-agents is not a docker agent prefix"),
        }
        assert!(parse_source("k8s:ctx/ns=box").is_err(), "a rename needs a container");
        assert!(matches_pattern("kind-nextops-agent-*", "kind-nextops-agent-cell-1"));
        assert!(!matches_pattern("kind-nextops-agent-*", "platform-devex-dev-admin"));
    }

    #[test]
    fn groups_persist_and_hit() {
        let path = temp_config("groups");
        let mut s = State::load(path.clone(), Default::default()).unwrap();
        s.auto_groups(&["ctx".into()]);
        assert_eq!(s.group_hit([50.0, 50.0]), Some((0, false)));
        assert_eq!(s.scene(800.0, 600.0, 0).groups[0].name, "ctx");
        s.place_group(0, [10.0, 20.0]);
        s.resize_group(0, [300.0, 200.0]);
        s.save().unwrap();
        let s2 = reload(&path);
        assert_eq!(s2.groups()[0].rect, [10.0, 20.0, 300.0, 200.0]);
        assert_eq!(s2.group_hit([310.0, 220.0]), Some((0, true)), "bottom-right handle resizes");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn replay_ends_at_now() {
        let (tx, rx) = mpsc::channel();
        let first = replay("1000\tp1\ta\tfirst\n3000\tp2\tb\tsecond\twith tab\n", 10_000, &tx).unwrap();
        assert_eq!(first, Some((8000, 10_000)), "replay returns the shifted first and last timestamps");
        let got: Vec<_> = rx.try_iter().map(|m| match m {
            Msg::Line { ts, app, line, .. } => (ts, app, line),
            Msg::Container(_) => unreachable!(),
        }).collect();
        assert_eq!(got, [(8000, "a".into(), "first".into()), (10_000, "b".into(), "second\twith tab".into())]);
        assert!(replay("not a row\n", 0, &tx).is_err());
    }

    #[test]
    fn replay_uses_renamed_box() {
        let (tx, rx) = mpsc::channel();
        replay("1000\tp1\tdashboard@cell-2cdb4c\tcell started\n", 2000, &tx).unwrap();
        let got: Vec<_> = rx.try_iter().map(|m| match m {
            Msg::Line { ts, container, app, line, .. } => (ts, container, app, line),
            Msg::Container(_) => unreachable!(),
        }).collect();
        assert_eq!(got, [(2000, "dashboard".into(), "cell-2cdb4c".into(), "cell started".into())]);
    }

    #[test]
    fn labels_on_the_same_anchor_stack() {
        let rules = Arc::new(
            rules::parse(
                r#"
- {container: a, line: 'call (\d+)', to: b, label: 'call $1', mode: arrow}
- {container: a, line: 'note (\d+)', label: 'note $1', mode: text}
"#,
            )
            .unwrap(),
        );
        let mut s = State::load(std::env::temp_dir().join("k8s-viz-unused.json"), rules).unwrap();
        for (i, line) in ["call 1", "call 2", "note 1", "note 2"].iter().enumerate() {
            s.apply(Msg::Line {
                ts: 1000 + i as u64,
                pod: "a-1".into(),
                container: "a".into(),
                app: "a".into(),
                line: (*line).into(),
            });
        }
        let sc = s.scene(800.0, 600.0, 1500);
        let y = |text: &str| sc.labels.iter().find(|l| l.text == text).unwrap().at[1];
        assert!((y("call 1") - y("call 2")).abs() >= LABEL_LINE - 0.1, "arrow labels stack");
        assert!((y("note 1") - y("note 2")).abs() >= LABEL_LINE - 0.1, "box labels stack");
    }

    #[test]
    fn renamed_source_puts_events_on_its_box() {
        let rules = Arc::new(
            rules::parse(
                r#"
- {pod: 'nop-dashboard-k8s-.*', line: 'agent started', label: 'agent up', mode: bold-text}
"#,
            )
            .unwrap(),
        );
        let mut s = State::load(std::env::temp_dir().join("k8s-viz-unused.json"), rules).unwrap();
        s.apply(Msg::Line {
            ts: 1000,
            pod: "nop-dashboard-k8s-695c48bff4-kdw5s".into(),
            container: "dashboard".into(),
            app: "cell-2cdb4c".into(),
            line: r#"{"level":"INFO","msg":"agent started"}"#.into(),
        });
        let sc = s.scene(800.0, 600.0, 1000);
        assert_eq!(sc.boxes.iter().map(|b| b.1.as_str()).collect::<Vec<_>>(), ["cell-2cdb4c"]);
        assert_eq!(sc.labels[0].text, "agent up");
    }

    #[test]
    fn camera_persists_in_rules() {
        let path = temp_config("view");
        let mut s = State::load(path.clone(), Default::default()).unwrap();
        s.save_camera([12.0, -5.0], 1.75);
        assert_eq!(reload(&path).camera(), ([12.0, -5.0], 1.75));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn log_filter_counts_and_pages() {
        let path = std::env::temp_dir().join(format!("k8s-viz-filter-{}.json", std::process::id()));
        let rules = Arc::new(rules::parse("- {container: a, line: x, label: l, mode: text}").unwrap());
        let mut s = State::load(path, rules).unwrap();
        for (i, text) in ["keep one", "drop", "keep two", "drop", "keep three"].iter().enumerate() {
            s.apply(Msg::Line {
                ts: 1000 + i as u64,
                pod: "a-1".into(),
                container: "a".into(),
                app: "a".into(),
                line: (*text).into(),
            });
        }
        let re = Regex::new("keep").unwrap();
        assert_eq!(s.matching_lines_before(2000, Some(&re)), 3);
        let texts = |lines: Vec<&LogLine>| lines.into_iter().map(|l| l.text.clone()).collect::<Vec<_>>();
        assert_eq!(texts(s.filtered_lines_before(2000, Some(&re), 0, 2)), ["keep two", "keep three"]);
        assert_eq!(texts(s.filtered_lines_before(2000, Some(&re), 2, 2)), ["keep one"]);
    }

    #[test]
    fn embedded_layout_and_groups_are_loaded() {
        let path = std::env::temp_dir().join(format!("k8s-viz-embedded-{}.json", std::process::id()));
        let mut s = State::load_with(
            path,
            Default::default(),
            HashMap::from([("a".to_string(), [10.0, 20.0])]),
            vec![Group { name: "g".into(), rect: [0.0, 0.0, 100.0, 80.0] }],
            View { pan: [5.0, 6.0], zoom: 1.5 },
        )
        .unwrap();
        s.apply(Msg::Container("a".into()));
        let sc = s.scene(800.0, 600.0, 0);
        assert_eq!(sc.boxes.iter().find(|(_, n)| n == "a").unwrap().0, [10.0, 20.0]);
        assert_eq!(sc.groups[0].name, "g");
        assert_eq!(s.camera(), ([5.0, 6.0], 1.5));
    }

    #[test]
    fn event_ttl_from_rules_expires_labels() {
        let rules = Arc::new(rules::parse("- {container: a, line: x, label: l, mode: text}").unwrap());
        let path = std::env::temp_dir().join(format!("k8s-viz-ttl-{}.json", std::process::id()));
        let mut s = State::load(path, rules).unwrap();
        s.set_event_ttl_ms(Some(100));
        for ts in [1000, 2000] {
            s.apply(Msg::Line {
                ts,
                pod: "a-1".into(),
                container: "a".into(),
                app: "a".into(),
                line: "x".into(),
            });
        }
        assert_eq!(s.scene(800.0, 600.0, 1050).labels.len(), 1, "first label is visible");
        assert_eq!(s.scene(800.0, 600.0, 2050).labels.len(), 1, "first expired, second visible");
        assert_eq!(s.scene(800.0, 600.0, 2200).labels.len(), 0, "both expired");
    }

    #[test]
    fn scene_at_any_time() {
        let rules = Arc::new(rules::parse(r"- {container: a, line: 'call (\d)', to: b, label: c$1, mode: arrow}").unwrap());
        let mut s = State::load(std::env::temp_dir().join("k8s-viz-unused.json"), rules).unwrap();
        let names = |sc: Scene| sc.boxes.into_iter().map(|b| b.1).collect::<Vec<_>>();
        assert_eq!(names(s.scene(800.0, 600.0, 0)), ["a", "b"], "named in the rules: boxes before any line");
        let line = |ts, l: &str| Msg::Line {
            ts,
            pod: "a-1".into(),
            container: "a".into(),
            app: "a".into(),
            line: l.into(),
        };
        // out of order on purpose
        s.apply(line(5000, "call 2"));
        s.apply(line(1000, "call 1"));
        s.apply(line(2000, "noise"));
        assert_eq!(s.first_ts(), Some(1000));
        assert!(s.scene(800.0, 600.0, 500).arrows.is_empty(), "edge not seen yet");
        let texts = |sc: Scene| sc.labels.into_iter().map(|l| l.text).collect::<Vec<_>>();
        assert_eq!(texts(s.scene(800.0, 600.0, 1500)), ["c1"]);
        assert_eq!(texts(s.scene(800.0, 600.0, 5500)), ["c2"], "c1 expired");
        assert_eq!(s.lines_before(2000, 5).iter().map(|l| (l.text.as_str(), l.matched)).collect::<Vec<_>>(), [("call 1", true), ("noise", false)]);
        assert_eq!(s.event_marks().count(), 2);
    }
}
