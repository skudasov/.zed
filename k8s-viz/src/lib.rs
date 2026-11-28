pub mod player;
pub mod record;
pub mod rules;

use futures::{AsyncBufReadExt, TryStreamExt};
use k8s_openapi::api::core::v1::Pod;
use kube::api::{Api, ListParams, LogParams};
use rules::{Event, Rule};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, mpsc};

pub enum Msg {
    Pod(String),
    /// a raw log line, `ts` in unix ms
    Line { ts: u64, app: String, line: String },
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

/// Flat drawing primitives, so each GUI backend only paints.
#[derive(Default)]
pub struct Scene {
    /// box center, app name
    pub boxes: Vec<(Pt, String)>,
    /// from, to (already clipped to box edges), active
    pub arrows: Vec<(Pt, Pt, bool)>,
    pub labels: Vec<Label>,
}

pub struct Label {
    pub at: Pt,
    /// true: `at` is the label's top-center, false: its bottom-center
    pub below: bool,
    pub text: String,
    pub rgb: u32,
    pub alpha: f32,
}

/// Everything seen so far, kept in time order so any moment can be redrawn (seeking is just a different `now`).
// shortcut: whole history lives in memory; fine for hours of logs, page from the recording file if it grows past that
#[derive(Default)]
pub struct State {
    rules: Arc<Vec<Rule>>,
    apps: Vec<String>,
    /// from, to, first time seen
    edges: Vec<(String, String, u64)>,
    lines: Vec<LogLine>,
    events: Vec<(u64, Event)>,
    /// box centers placed by hand, persisted to `layout_path`
    pinned: HashMap<String, Pt>,
    layout_path: Option<PathBuf>,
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
        Ok(State {
            rules,
            pinned,
            layout_path: Some(path),
            ..Default::default()
        })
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
        if let Some(p) = &self.layout_path {
            std::fs::write(p, serde_json::to_string_pretty(&self.pinned)?)?;
        }
        Ok(())
    }

    fn add_app(&mut self, a: &str) {
        if !self.apps.iter().any(|x| x == a) {
            self.apps.push(a.into());
        }
    }

    pub fn apply(&mut self, msg: Msg) {
        let (ts, app, line) = match msg {
            Msg::Pod(a) => return self.add_app(&a),
            Msg::Line { ts, app, line } => (ts, app, line),
        };
        self.add_app(&app);
        let ev = rules::apply(&self.rules, &app, &line);
        // streams from different pods can arrive slightly out of order
        let i = self.lines.partition_point(|l| l.ts <= ts);
        self.lines.insert(i, LogLine { ts, app, text: line, matched: ev.is_some() });
        let Some(ev) = ev else { return };
        if let Some(to) = &ev.to {
            self.add_app(to);
            match self.edges.iter_mut().find(|(a, b, _)| *a == ev.from && b == to) {
                Some(e) => e.2 = e.2.min(ts),
                None => self.edges.push((ev.from.clone(), to.clone(), ts)),
            }
        }
        let i = self.events.partition_point(|(t, _)| *t <= ts);
        self.events.insert(i, (ts, ev));
    }

    /// First and last log line time.
    pub fn span(&self) -> Option<(u64, u64)> {
        Some((self.lines.first()?.ts, self.lines.last()?.ts))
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
        let twin = self.edges.iter().any(|(x, y, _)| x == b && y == a);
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
        for (a, b, _) in self.edges.iter().filter(|e| e.2 <= now) {
            let active = bubbles.iter().any(|(_, ev)| &ev.from == a && ev.to.as_ref() == Some(b));
            let (pa, pb) = (pos(a), pos(b));
            let len = ((pb[0] - pa[0]).powi(2) + (pb[1] - pa[1]).powi(2))
                .sqrt()
                .max(1e-3);
            let d = [(pb[0] - pa[0]) / len, (pb[1] - pa[1]) / len];
            // distance from box center to its border along d, so arrows start/end at the edge
            let pad = (POD_SIZE[0] / 2.0 / d[0].abs()).min(POD_SIZE[1] / 2.0 / d[1].abs()) + 4.0;
            let o = self.side(a, b, d);
            s.arrows.push((
                [pa[0] + d[0] * pad + o[0], pa[1] + d[1] * pad + o[1]],
                [pb[0] - d[0] * pad + o[0], pb[1] - d[1] * pad + o[1]],
                active,
            ));
        }
        for (ts, ev) in bubbles {
            let age = (now - ts) as f32 / 1000.0;
            let p = pos(&ev.from);
            let (at, below) = match &ev.to {
                Some(to) => {
                    let q = pos(to);
                    let len = ((q[0] - p[0]).powi(2) + (q[1] - p[1]).powi(2))
                        .sqrt()
                        .max(1e-3);
                    let o = self.side(&ev.from, to, [(q[0] - p[0]) / len, (q[1] - p[1]) / len]);
                    // label sits on the arrow's own side, so a reply's label doesn't cover the request's
                    let below = o[1] > 0.0;
                    (
                        [
                            (p[0] + q[0]) / 2.0 + o[0] * 2.0,
                            (p[1] + q[1]) / 2.0
                                + o[1] * 2.0
                                + if below {
                                    age * 15.0
                                } else {
                                    -10.0 - age * 15.0
                                },
                        ],
                        below,
                    )
                }
                None => ([p[0], p[1] + POD_SIZE[1] / 2.0 + 4.0 + age * 15.0], true),
            };
            let rgb = if ev.error { 0xcb5e65 } else { 0xf4c37b }; // Herdr theme red / yellow
            s.labels.push(Label {
                at,
                below,
                text: ev.text.clone(),
                rgb,
                alpha: 1.0 - age * 1000.0 / BUBBLE_TTL_MS as f32,
            });
        }
        s
    }
}

/// `<namespace> <rules.txt>`: streams the namespace's logs (recording them) in a background thread.
/// The returned state remembers box positions in `<rules file>.layout.json`.
pub fn start() -> anyhow::Result<(mpsc::Receiver<Msg>, State)> {
    let mut args = std::env::args().skip(1);
    let (Some(src), Some(rules_path)) = (args.next(), args.next()) else {
        anyhow::bail!("usage: <bin> <namespace> <rules.txt>")
    };
    let rules = Arc::new(rules::parse(&std::fs::read_to_string(&rules_path)?)?);
    let state = State::load(PathBuf::from(&rules_path).with_extension("layout.json"), rules)?;
    let (tx, rx) = mpsc::channel();
    let (rec, rec_path) = record::recorder(&src)?;
    eprintln!("recording to {rec_path}");
    let rt = tokio::runtime::Runtime::new()?;
    std::thread::spawn(move || {
        rt.block_on(async {
            if let Err(e) = watch(src, rec, tx).await {
                eprintln!("k8s: {e:#}");
            }
            std::future::pending::<()>().await // keep the runtime alive for the log tasks
        })
    });
    Ok((rx, state))
}

async fn watch(ns: String, rec: record::Recorder, tx: mpsc::Sender<Msg>) -> anyhow::Result<()> {
    let pods: Api<Pod> = Api::namespaced(kube::Client::try_default().await?, &ns);
    // shortcut: pods listed once at startup, restarted/new pods are missed; use kube::runtime::watcher when needed
    for pod in pods.list(&ListParams::default()).await? {
        let (Some(name), Some(app)) = (
            pod.metadata.name,
            pod.metadata.labels.and_then(|l| l.get("app").cloned()),
        ) else {
            continue;
        };
        tx.send(Msg::Pod(app.clone()))?;
        let (pods, rec, tx) = (pods.clone(), rec.clone(), tx.clone());
        tokio::spawn(async move {
            let lp = LogParams {
                follow: true,
                tail_lines: Some(0),
                ..Default::default()
            };
            let res: anyhow::Result<()> = async {
                let mut lines = pods.log_stream(&name, &lp).await?.lines();
                while let Some(line) = lines.try_next().await? {
                    let ts = record::record(&rec, &app, &line);
                    tx.send(Msg::Line { ts, app: app.clone(), line })?;
                }
                Ok(())
            }
            .await;
            eprintln!("log stream {name} ended: {res:?}");
        });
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
        s.apply(Msg::Pod("a".into()));
        let c = s.scene(800.0, 600.0, 0).boxes[0].0;
        assert_eq!(s.hit([c[0] + 10.0, c[1]]), Some(("a".into(), [10.0, 0.0])));
        assert_eq!(s.hit([c[0] + POD_SIZE[0], c[1]]), None);
        s.place("a", [100.0, 50.0]);
        s.save().unwrap();
        let mut s2 = State::load(path.clone(), Default::default()).unwrap();
        s2.apply(Msg::Pod("a".into()));
        assert_eq!(s2.scene(800.0, 600.0, 0).boxes[0].0, [100.0, 50.0]);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn scene_at_any_time() {
        let rules = Arc::new(rules::parse("a | call (\\d) | b | c$1").unwrap());
        let mut s = State::load(std::env::temp_dir().join("k8s-viz-unused.json"), rules).unwrap();
        let line = |ts, l: &str| Msg::Line { ts, app: "a".into(), line: l.into() };
        // out of order on purpose
        s.apply(line(5000, "call 2"));
        s.apply(line(1000, "call 1"));
        s.apply(line(2000, "noise"));
        assert_eq!(s.span(), Some((1000, 5000)));
        assert!(s.scene(800.0, 600.0, 500).arrows.is_empty(), "edge not seen yet");
        let texts = |sc: Scene| sc.labels.into_iter().map(|l| l.text).collect::<Vec<_>>();
        assert_eq!(texts(s.scene(800.0, 600.0, 1500)), ["c1"]);
        assert_eq!(texts(s.scene(800.0, 600.0, 5500)), ["c2"], "c1 expired");
        assert_eq!(s.lines_before(2000, 5).iter().map(|l| (l.text.as_str(), l.matched)).collect::<Vec<_>>(), [("call 1", true), ("noise", false)]);
        assert_eq!(s.event_marks().count(), 2);
    }
}
