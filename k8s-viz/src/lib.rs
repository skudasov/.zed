pub mod player;
pub mod record;
pub mod rules;

use futures::{AsyncBufReadExt, TryStreamExt};
use k8s_openapi::api::core::v1::Pod;
use kube::api::{Api, ListParams, LogParams};
use rules::{Event, Mode, Rule};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, mpsc};

pub enum Msg {
    /// a container whose logs are being read
    Container(String),
    /// a raw log line, `ts` in unix ms; `app` is its container
    Line { ts: u64, pod: String, app: String, line: String },
}

pub struct LogLine {
    pub ts: u64,
    pub app: String,
    pub text: String,
    /// a rule turned it into an event
    pub matched: bool,
}

pub type Pt = [f32; 2];

pub const POD_SIZE: Pt = [140.0, 50.0];
const BUBBLE_TTL_MS: u64 = 3000;
/// vertical distance between labels that share an anchor
const LABEL_LINE: f32 = 18.0;

/// Flat drawing primitives, so each GUI backend only paints.
#[derive(Default)]
pub struct Scene {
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
    /// box centers placed by hand, persisted to `layout_path`
    pinned: HashMap<String, Pt>,
    layout_path: PathBuf,
    /// boxes as last laid out, for hit-testing
    placed: Vec<(Pt, String)>,
}

impl State {
    /// Starts with box positions from `path` when it exists.
    pub fn load(path: PathBuf, rules: Arc<Vec<Rule>>) -> anyhow::Result<Self> {
        let pinned = match std::fs::read_to_string(&path) {
            Ok(s) => serde_json::from_str(&s)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
            Err(e) => return Err(e.into()),
        };
        let mut s = State {
            rules,
            pinned,
            layout_path: path,
            ..Default::default()
        };
        for n in rules::names(&s.rules) {
            s.add_app(&n);
        }
        Ok(s)
    }

    /// The app whose box contains `p`, and `p` relative to that box's center.
    pub fn hit(&self, p: Pt) -> Option<(String, Pt)> {
        self.placed.iter().rev().find_map(|(c, a)| {
            let d = [p[0] - c[0], p[1] - c[1]];
            (d[0].abs() <= POD_SIZE[0] / 2.0 && d[1].abs() <= POD_SIZE[1] / 2.0)
                .then(|| (a.clone(), d))
        })
    }

    pub fn place(&mut self, app: &str, center: Pt) {
        self.pinned.insert(app.into(), center);
    }

    pub fn save(&self) -> anyhow::Result<()> {
        Ok(std::fs::write(&self.layout_path, serde_json::to_string_pretty(&self.pinned)?)?)
    }

    fn add_app(&mut self, a: &str) {
        if !self.apps.iter().any(|x| x == a) {
            self.apps.push(a.into());
        }
    }

    pub fn apply(&mut self, msg: Msg) {
        let (ts, pod, app, line) = match msg {
            Msg::Container(a) => return self.add_app(&a),
            Msg::Line { ts, pod, app, line } => (ts, pod, app, line),
        };
        self.add_app(&app);
        let ev = rules::apply(&self.rules, &pod, &app, &line);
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
        let start = self.events.partition_point(|(t, _)| *t + BUBBLE_TTL_MS <= now);
        let bubbles = &self.events[start..end];
        let radius = (w.min(h) / 2.0 - POD_SIZE[0]).max(50.0);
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
            boxes: self.apps.iter().map(|a| (pos(a), a.clone())).collect(),
            ..Default::default()
        };
        self.placed = s.boxes.clone();
        for (a, b, _, dotted) in self.edges.iter().filter(|e| e.2 <= now) {
            let active = bubbles.iter().any(|(_, ev)| &ev.from == a && ev.to.as_ref() == Some(b));
            let (pa, pb) = (pos(a), pos(b));
            let d = dir(pa, pb);
            // distance from box center to its border along d, so arrows start/end at the edge
            let pad = (POD_SIZE[0] / 2.0 / d[0].abs()).min(POD_SIZE[1] / 2.0 / d[1].abs()) + 4.0;
            let o = self.side(a, b, d);
            s.arrows.push((
                [pa[0] + d[0] * pad + o[0], pa[1] + d[1] * pad + o[1]],
                [pb[0] - d[0] * pad + o[0], pb[1] - d[1] * pad + o[1]],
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
                None => ([p[0], p[1] + POD_SIZE[1] / 2.0 + 4.0 + lane * LABEL_LINE], true),
            };
            s.labels.push(Label {
                at,
                below,
                text: ev.text.clone(),
                error: ev.error,
                bold: ev.mode == Mode::BoldText,
                alpha: 1.0 - age * 1000.0 / BUBBLE_TTL_MS as f32,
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

/// `<namespace> <rules.yaml>`: streams the namespace's container logs (recording them) in a background thread.
/// `<recording.tsv> <rules.yaml>`: replays a recording instead. The returned state remembers box
/// positions in `<rules file>.layout.json`.
pub fn start() -> anyhow::Result<(mpsc::Receiver<Msg>, State)> {
    let mut args = std::env::args().skip(1);
    let (Some(src), Some(rules_path)) = (args.next(), args.next()) else {
        anyhow::bail!("usage: <bin> <namespace or recording.tsv> <rules.yaml>")
    };
    let rules = Arc::new(rules::parse(&std::fs::read_to_string(&rules_path)?)?);
    let watch_rules = rules.clone();
    let state = State::load(PathBuf::from(&rules_path).with_extension("layout.json"), rules)?;
    let (tx, rx) = mpsc::channel();
    if src.ends_with(".tsv") {
        replay(&std::fs::read_to_string(&src)?, record::now_ms(), &tx)?;
        return Ok((rx, state));
    }
    let (rec, rec_path) = record::recorder(&src)?;
    eprintln!("recording to {rec_path}");
    let rt = tokio::runtime::Runtime::new()?;
    std::thread::spawn(move || {
        rt.block_on(async {
            if let Err(e) = watch(src, rec, tx, watch_rules).await {
                eprintln!("k8s: {e:#}");
            }
            std::future::pending::<()>().await // keep the runtime alive for the log tasks
        })
    });
    Ok((rx, state))
}

/// Sends every row of a recording at once, shifted so its last line happened at `now`: the whole
/// recording is history to scrub or play, and the app runs as it does live.
fn replay(tsv: &str, now: u64, tx: &mpsc::Sender<Msg>) -> anyhow::Result<()> {
    let mut rows = vec![];
    for (n, row) in tsv.lines().enumerate() {
        let mut f = row.splitn(4, '\t');
        let (Some(ts), Some(pod), Some(app), Some(line)) = (f.next().and_then(|t| t.parse::<u64>().ok()), f.next(), f.next(), f.next()) else {
            anyhow::bail!("recording line {}: want <unix ms>\\t<pod>\\t<container>\\t<line>", n + 1)
        };
        rows.push((ts, pod, app, line));
    }
    let shift = now.saturating_sub(rows.iter().map(|r| r.0).max().unwrap_or(now));
    for (ts, pod, app, line) in rows {
        tx.send(Msg::Line { ts: ts + shift, pod: pod.into(), app: app.into(), line: line.into() })?;
    }
    Ok(())
}

/// One log stream per container a rule selects, named by the container: that's the box and what
/// rules match. Everything else in the namespace is ignored, so no idle boxes for unrelated pods.
async fn watch(ns: String, rec: record::Recorder, tx: mpsc::Sender<Msg>, rules: Arc<Vec<Rule>>) -> anyhow::Result<()> {
    let pods: Api<Pod> = Api::namespaced(kube::Client::try_default().await?, &ns);
    // shortcut: pods listed once at startup, restarted/new pods are missed; use kube::runtime::watcher when needed
    for pod in pods.list(&ListParams::default()).await? {
        let (Some(name), Some(spec)) = (pod.metadata.name, pod.spec) else {
            continue;
        };
        for c in spec.containers.into_iter().map(|c| c.name) {
            if !rules::selects(&rules, &name, &c) {
                continue;
            }
            let app = c.clone();
            tx.send(Msg::Container(app.clone()))?;
            let (pods, rec, tx, name) = (pods.clone(), rec.clone(), tx.clone(), name.clone());
            let lp = LogParams {
                container: Some(c),
                follow: true,
                tail_lines: Some(0),
                ..Default::default()
            };
            tokio::spawn(async move {
                let res: anyhow::Result<()> = async {
                    let mut lines = pods.log_stream(&name, &lp).await?.lines();
                    while let Some(line) = lines.try_next().await? {
                        let ts = record::record(&rec, &name, &app, &line);
                        tx.send(Msg::Line { ts, pod: name.clone(), app: app.clone(), line })?;
                    }
                    Ok(())
                }
                .await;
                eprintln!("log stream {name}/{app} ended: {res:?}");
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drag_and_persist() {
        let path = std::env::temp_dir().join(format!("k8s-viz-test-{}.json", std::process::id()));
        let mut s = State::load(path.clone(), Default::default()).unwrap();
        s.apply(Msg::Container("a".into()));
        let c = s.scene(800.0, 600.0, 0).boxes[0].0;
        assert_eq!(s.hit([c[0] + 10.0, c[1]]), Some(("a".into(), [10.0, 0.0])));
        assert_eq!(s.hit([c[0] + POD_SIZE[0], c[1]]), None);
        s.place("a", [100.0, 50.0]);
        s.save().unwrap();
        let mut s2 = State::load(path.clone(), Default::default()).unwrap();
        s2.apply(Msg::Container("a".into()));
        assert_eq!(s2.scene(800.0, 600.0, 0).boxes[0].0, [100.0, 50.0]);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn replay_ends_at_now() {
        let (tx, rx) = mpsc::channel();
        replay("1000\tp1\ta\tfirst\n3000\tp2\tb\tsecond\twith tab\n", 10_000, &tx).unwrap();
        let got: Vec<_> = rx.try_iter().map(|m| match m {
            Msg::Line { ts, app, line, .. } => (ts, app, line),
            Msg::Container(_) => unreachable!(),
        }).collect();
        assert_eq!(got, [(8000, "a".into(), "first".into()), (10_000, "b".into(), "second\twith tab".into())]);
        assert!(replay("not a row\n", 0, &tx).is_err());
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
            s.apply(Msg::Line { ts: 1000 + i as u64, pod: "a-1".into(), app: "a".into(), line: (*line).into() });
        }
        let sc = s.scene(800.0, 600.0, 1500);
        let y = |text: &str| sc.labels.iter().find(|l| l.text == text).unwrap().at[1];
        assert!((y("call 1") - y("call 2")).abs() >= LABEL_LINE - 0.1, "arrow labels stack");
        assert!((y("note 1") - y("note 2")).abs() >= LABEL_LINE - 0.1, "box labels stack");
    }

    #[test]
    fn scene_at_any_time() {
        let rules = Arc::new(rules::parse(r"- {container: a, line: 'call (\d)', to: b, label: c$1, mode: arrow}").unwrap());
        let mut s = State::load(std::env::temp_dir().join("k8s-viz-unused.json"), rules).unwrap();
        let names = |sc: Scene| sc.boxes.into_iter().map(|b| b.1).collect::<Vec<_>>();
        assert_eq!(names(s.scene(800.0, 600.0, 0)), ["a", "b"], "named in the rules: boxes before any line");
        let line = |ts, l: &str| Msg::Line { ts, pod: "a-1".into(), app: "a".into(), line: l.into() };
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
