use gpui::{
    App, Application, Bounds, Context, FocusHandle, Hsla, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels, Point, Render, SharedString,
    ScrollWheelEvent, TextRun, Window, WindowBounds, WindowOptions, canvas, div, font, point,
    prelude::*, px, quad, rgb, size,
};
use k8s_viz::player::{Mode, Player};
use k8s_viz::record::now_ms;
use k8s_viz::{GROUP_HANDLE, Msg, CONTAINER_TEXT_SIZE, Pt, Scene, State, container_size};
use regex::Regex;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Instant;

/// raw log lines shown in the pane at once
const LOG_LINES: usize = 8;

struct Viz {
    rx: mpsc::Receiver<Msg>,
    state: State,
    player: Player,
    last_frame: Instant,
    /// app being dragged and where it was grabbed, relative to the box center
    drag: Option<(String, Pt)>,
    /// group being dragged and the grab point relative to its top-left
    group_drag: Option<(usize, Pt)>,
    /// group whose bottom-right handle is being dragged
    group_resize: Option<usize>,
    /// camera: screen-space offset and scale of the graph
    pan: Pt,
    zoom: f32,
    /// playback speed multiplier for the timeline (0.25..4)
    speed: f32,
    /// replay uses a fixed first..last span; live mode follows the wall clock
    replay_span: Option<(u64, u64)>,
    /// Some: incoming events are dropped and the timeline is frozen at this time
    paused_at: Option<u64>,
    /// regex filter for the log pane, and the compiled form (None when empty/invalid)
    log_filter: String,
    log_filter_re: Option<Regex>,
    /// typing into the filter field
    log_editing: bool,
    /// how many matching lines are skipped from the newest end
    log_scroll: usize,
    /// dragging the timeline knob
    scrub: bool,
    /// graph and timeline bounds from the last paint, to turn window coords into their coords
    graph: Rc<Cell<Bounds<Pixels>>>,
    timeline: Rc<Cell<Bounds<Pixels>>>,
    focus: FocusHandle,
}

impl Viz {
    fn at(&self, p: Point<Pixels>) -> Pt {
        let o = self.graph.get().origin;
        scene_at([f32::from(p.x - o.x), f32::from(p.y - o.y)], self.pan, self.zoom)
    }

    fn zoom_at(&mut self, factor: f32, cursor: Point<Pixels>) {
        let o = self.graph.get().origin;
        (self.pan, self.zoom) = zoomed(
            self.pan,
            self.zoom,
            factor,
            [f32::from(cursor.x - o.x), f32::from(cursor.y - o.y)],
        );
        self.state.save_camera(self.pan, self.zoom);
    }

    fn zoom_center(&mut self, factor: f32) {
        let b = self.graph.get();
        let c = point(
            b.origin.x + px(f32::from(b.size.width) / 2.0),
            b.origin.y + px(f32::from(b.size.height) / 2.0),
        );
        self.zoom_at(factor, c);
    }

    fn scroll(&mut self, ev: &ScrollWheelEvent) {
        let d = ev.delta.pixel_delta(px(20.0));
        let (dx, dy) = (f32::from(d.x), f32::from(d.y));
        if ev.modifiers.platform || ev.modifiers.control {
            self.zoom_at((dy * 0.005).exp(), ev.position);
        } else {
            self.pan = [self.pan[0] + dx, self.pan[1] + dy];
            self.state.save_camera(self.pan, self.zoom);
        }
    }

    fn scrub_to(&mut self, p: Point<Pixels>) {
        let b = self.timeline.get();
        self.player
            .seek_frac(f32::from(p.x - b.origin.x) / f32::from(b.size.width).max(1.0));
    }

    fn step(&mut self, ms: f64) {
        self.player.seek(self.player.cursor + ms);
    }

    /// One button for both modes. Live: stop/resume events (resume jumps to now). Replay:
    /// stop/play the timeline; play at the end restarts from the first line.
    fn toggle_play(&mut self) {
        if self.replay_span.is_some() {
            if self.player.mode == Mode::Playing {
                self.player.toggle();
            } else {
                self.player.play();
            }
        } else if self.paused_at.take().is_some() {
            self.player.go_live();
        } else {
            self.paused_at = Some(self.player.now());
        }
    }

    fn playing(&self) -> bool {
        if self.replay_span.is_some() {
            self.player.mode == Mode::Playing
        } else {
            self.paused_at.is_none()
        }
    }

    /// j/k: step 50ms back/forward; J/K: step 1s; space play/stop, end = live, / filters logs
    fn key(&mut self, ev: &KeyDownEvent) {
        if self.log_editing {
            match ev.keystroke.key.as_str() {
                "escape" | "enter" => self.log_editing = false,
                "backspace" => {
                    self.log_filter.pop();
                    self.recompile_filter();
                }
                _ => {
                    if let Some(ch) = ev.keystroke.key_char.as_deref()
                        && !ev.keystroke.modifiers.platform
                        && !ev.keystroke.modifiers.control
                    {
                        self.log_filter.push_str(ch);
                        self.recompile_filter();
                    }
                }
            }
            return;
        }
        let key = ev.keystroke.key.to_ascii_lowercase();
        if ev.keystroke.modifiers.platform && key == "s" {
            self.speed = changed_speed(self.speed, ev.keystroke.modifiers.shift);
            return;
        }
        match (key.as_str(), ev.keystroke.modifiers.shift) {
            ("j", false) => self.step(-50.0),
            ("k", false) => self.step(50.0),
            ("j", true) => self.step(-1000.0),
            ("k", true) => self.step(1000.0),
            ("space", _) => self.toggle_play(),
            ("end", _) => {
                self.paused_at = None;
                self.player.go_live();
            }
            ("/", _) => self.log_editing = true,
            ("+", _) | ("=", _) => self.zoom_center(1.25),
            ("-", _) => self.zoom_center(0.8),
            ("0", _) => {
                self.zoom = 1.0;
                self.pan = [0.0, 0.0];
                self.state.save_camera(self.pan, self.zoom);
            }
            _ => {}
        }
    }

    /// Recompiles the log filter after every edit; an invalid regex shows red and filters nothing.
    fn recompile_filter(&mut self) {
        self.log_scroll = 0;
        self.log_filter_re = if self.log_filter.is_empty() {
            None
        } else {
            Regex::new(&self.log_filter).ok()
        };
    }

    /// Scroll the log pane; positive `dy` (wheel down) moves toward newer lines.
    fn scroll_log(&mut self, dy: f32) {
        let step = (dy / 14.0).round() as i32;
        if step == 0 {
            return;
        }
        let total = self
            .state
            .matching_lines_before(self.player.now(), self.log_filter_re.as_ref());
        let max = total.saturating_sub(LOG_LINES) as i32;
        self.log_scroll = (self.log_scroll as i32 - step).clamp(0, max) as usize;
    }
}

/// Screen-relative point -> scene point, for hit-testing.
fn scene_at(p: Pt, pan: Pt, zoom: f32) -> Pt {
    [(p[0] - pan[0]) / zoom, (p[1] - pan[1]) / zoom]
}

/// Playback speed in fixed 10% steps, clamped to 10%..400%.
fn changed_speed(speed: f32, faster: bool) -> f32 {
    (speed + if faster { 0.1 } else { -0.1 }).clamp(0.1, 4.0)
}

/// New pan/zoom that keeps the scene point under `cursor` fixed.
fn zoomed(pan: Pt, zoom: f32, factor: f32, cursor: Pt) -> (Pt, f32) {
    let new = (zoom * factor).clamp(0.25, 4.0);
    ([cursor[0] - (cursor[0] - pan[0]) * new / zoom, cursor[1] - (cursor[1] - pan[1]) * new / zoom], new)
}

/// Herdr's "zed" theme (herdr-app/themes/zed.json), so the window sits beside Herdr as one app.
mod herdr {
    pub const CANVAS: u32 = 0x303135;
    pub const SURFACE: u32 = 0x2e3032;
    pub const RAISED: u32 = 0x434748;
    pub const HOVER: u32 = 0x464949;
    pub const SELECTED: u32 = 0x3c464d;
    pub const BORDER: u32 = 0x3a4349;
    pub const FOREGROUND: u32 = 0xfff9ec;
    pub const DIM: u32 = 0x6f757f;
    pub const ACCENT: u32 = 0xffe9d1;
    pub const RED: u32 = 0xcb5e65;
    pub const YELLOW: u32 = 0xf4c37b;
    pub const BLUE: u32 = 0x82a9ca;
    pub const FONT: &str = "JetBrains Mono";
}

fn color(hex: u32, alpha: f32) -> Hsla {
    let mut c = rgb(hex);
    c.a = alpha;
    c.into()
}

/// `HH:MM:SS.mmm` UTC
fn clock(ms: u64) -> String {
    let s = ms / 1000 % 86400;
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        s / 3600,
        s / 60 % 60,
        s % 60,
        ms % 1000
    )
}

/// `dash`: dash and gap length in px, 0 for a solid line.
fn line(path: &[Pt], o: Point<Pixels>, c: Hsla, w: f32, dash: f32, window: &mut Window) {
    let mut b = PathBuilder::stroke(px(w));
    if dash > 0.0 {
        b = b.dash_array(&[px(dash)]);
    }
    b.move_to(o + point(px(path[0][0]), px(path[0][1])));
    for p in &path[1..] {
        b.line_to(o + point(px(p[0]), px(p[1])));
    }
    if let Ok(p) = b.build() {
        window.paint_path(p, c);
    }
}

/// Centered horizontally on `at`; `below` means `at` is the text's top, else its bottom.
fn text(
    s: &str,
    at: Pt,
    below: bool,
    size: f32,
    bold: bool,
    c: Hsla,
    o: Point<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let run = TextRun {
        len: s.len(),
        font: gpui::Font { weight: if bold { gpui::FontWeight::BOLD } else { gpui::FontWeight::NORMAL }, ..font(herdr::FONT) },
        color: c,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped =
        window
            .text_system()
            .shape_line(SharedString::from(s.to_string()), px(size), &[run], None);
    let h = size * 1.3;
    let y = if below { at[1] } else { at[1] - h };
    let origin = o + point(px(at[0]) - shaped.width / 2.0, px(y));
    shaped.paint(origin, px(h), window, cx).ok();
}

fn paint(s: Scene, o: Point<Pixels>, zoom: f32, pan: Pt, window: &mut Window, cx: &mut App) {
    let sp = |p: Pt| [pan[0] + p[0] * zoom, pan[1] + p[1] * zoom];
    for g in &s.groups {
        let [x, y, w, h] = g.rect;
        let [sx, sy] = sp([x, y]);
        let (sw, sh) = (w * zoom, h * zoom);
        let bounds = Bounds {
            origin: o + point(px(sx), px(sy)),
            size: size(px(sw), px(sh)),
        };
        window.paint_quad(quad(
            bounds,
            px(8.),
            color(herdr::BLUE, 0.05),
            px(1.5),
            color(herdr::BLUE, 0.45),
            Default::default(),
        ));
        let handle = GROUP_HANDLE * zoom;
        let hb = Bounds {
            origin: o + point(px(sx + sw - handle), px(sy + sh - handle)),
            size: size(px(handle), px(handle)),
        };
        window.paint_quad(quad(
            hb,
            px(2.),
            color(herdr::BLUE, 0.25),
            px(1.),
            color(herdr::BLUE, 0.55),
            Default::default(),
        ));
        text(
            &g.name,
            [sx + sw / 2.0, sy + 8.0 * zoom],
            true,
            14.0 * zoom,
            true,
            color(herdr::FOREGROUND, 0.75),
            o,
            window,
            cx,
        );
    }
    for (a, b, active, dotted) in s.arrows {
        let c = if active {
            color(herdr::YELLOW, 1.0)
        } else {
            color(herdr::DIM, 1.0)
        };
        let (a, b) = (sp(a), sp(b));
        line(&[a, b], o, c, 2.0 * zoom, if dotted { 4.0 * zoom } else { 0.0 }, window);
        // arrowhead: two short strokes back from the tip, ±0.5 rad
        let ang = (b[1] - a[1]).atan2(b[0] - a[0]);
        for side in [-0.5f32, 0.5] {
            let t = ang + std::f32::consts::PI + side;
            line(
                &[b, [b[0] + 12.0 * zoom * t.cos(), b[1] + 12.0 * zoom * t.sin()]],
                o,
                c,
                2.0 * zoom,
                0.0,
                window,
            );
        }
    }
    for (c, name) in &s.boxes {
        let [sx, sy] = sp(*c);
        let [bw, bh] = container_size(name);
        let origin = o + point(
            px(sx - bw / 2.0 * zoom),
            px(sy - bh / 2.0 * zoom),
        );
        let bounds = Bounds {
            origin,
            size: size(px(bw * zoom), px(bh * zoom)),
        };
        window.paint_quad(quad(
            bounds,
            px(6.),
            rgb(herdr::SELECTED),
            px(1.5),
            rgb(herdr::BLUE),
            Default::default(),
        ));
        text(
            name,
            [sx, sy + 10.0 * zoom],
            false,
            CONTAINER_TEXT_SIZE * zoom,
            false,
            color(herdr::FOREGROUND, 1.0),
            o,
            window,
            cx,
        );
    }
    for l in &s.labels {
        text(
            &l.text,
            sp(l.at),
            l.below,
            13.0 * zoom,
            l.bold,
            color(if l.error { herdr::RED } else { herdr::YELLOW }, l.alpha),
            o,
            window,
            cx,
        );
    }
}

/// At most one timeline mark per this many columns; a recording with tens of thousands of events
/// must not turn the first frame into tens of thousands of paths.
const TIMELINE_BUCKETS: usize = 400;

/// Coalesce events into timeline columns, keeping the error flag. Without this, replaying a long
/// recording draws one path per event before the window can paint.
fn bucket_marks(events: impl Iterator<Item = (u64, bool)>, span: (u64, u64)) -> Vec<(f32, bool)> {
    let (start, end) = span;
    let width = end.saturating_sub(start).max(1) as f64;
    let mut cols = [(false, false); TIMELINE_BUCKETS];
    for (ts, error) in events {
        let f = (ts.saturating_sub(start) as f64 / width).clamp(0.0, 1.0);
        let i = ((f * (TIMELINE_BUCKETS - 1) as f64) as usize).min(TIMELINE_BUCKETS - 1);
        cols[i] = (true, cols[i].1 || error);
    }
    cols.iter()
        .enumerate()
        .filter_map(|(i, &(seen, error))| {
            seen.then_some((i as f32 / (TIMELINE_BUCKETS - 1) as f32, error))
        })
        .collect()
}

/// Track with a mark per event (red for errors) and a knob at `cursor`, all as 0..=1 fractions.
fn paint_timeline(b: Bounds<Pixels>, marks: &[(f32, bool)], cursor: f32, window: &mut Window) {
    let (w, h) = (f32::from(b.size.width), f32::from(b.size.height));
    let o = b.origin;
    line(
        &[[0.0, h / 2.0], [w, h / 2.0]],
        o,
        color(herdr::BORDER, 1.0),
        2.0,
        0.0,
        window,
    );
    // One path per colour, not one per mark: replaying a long recording must not create thousands
    // of paint primitives on the first frame.
    let mut normal = PathBuilder::stroke(px(1.0));
    let mut errors = PathBuilder::stroke(px(1.0));
    for &(f, err) in marks {
        let path = if err { &mut errors } else { &mut normal };
        let x = f * w;
        path.move_to(o + point(px(x), px(h * 0.25)));
        path.line_to(o + point(px(x), px(h * 0.75)));
    }
    if let Ok(p) = normal.build() {
        window.paint_path(p, color(herdr::YELLOW, 0.5));
    }
    if let Ok(p) = errors.build() {
        window.paint_path(p, color(herdr::RED, 1.0));
    }
    let x = cursor * w;
    let knob = Bounds {
        origin: o + point(px(x - 4.0), px(0.)),
        size: size(px(8.), px(h)),
    };
    window.paint_quad(quad(
        knob,
        px(2.),
        rgb(herdr::ACCENT),
        px(0.),
        rgb(herdr::ACCENT),
        Default::default(),
    ));
}

fn button(
    id: &'static str,
    label: impl Into<SharedString>,
    cx: &mut Context<Viz>,
    f: impl Fn(&mut Viz) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px_2()
        .py_0p5()
        .rounded_sm()
        .bg(rgb(herdr::RAISED))
        .hover(|s| s.bg(rgb(herdr::HOVER)))
        .cursor_pointer()
        .child(label.into())
        .on_click(cx.listener(move |this, _, _, _| f(this)))
}

impl Render for Viz {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        while let Ok(msg) = self.rx.try_recv() {
            if self.paused_at.is_none() {
                self.state.apply(msg);
            }
        }
        let now = now_ms();
        let (span, paused) = if let Some((first, last)) = self.replay_span {
            ((first, last), false)
        } else {
            let paused = self.paused_at.is_some();
            let end = self.paused_at.unwrap_or(now);
            ((self.state.first_ts().unwrap_or(now), end), paused)
        };
        if !paused {
            self.player
                .tick(self.last_frame.elapsed().as_secs_f64() * 1000.0 * self.speed as f64, span);
        }
        self.last_frame = Instant::now();
        let t = if self.replay_span.is_some() {
            self.player.now()
        } else {
            self.paused_at.unwrap_or(self.player.now())
        };

        let g = self.graph.get().size;
        let scene = self.state.scene(f32::from(g.width), f32::from(g.height), t);
        let frac = |ts: u64| (ts - span.0) as f32 / (span.1 - span.0).max(1) as f32;
        let marks = bucket_marks(self.state.event_marks(), span);
        let cursor = frac(t);
        let log: Vec<_> = self
            .state
            .filtered_lines_before(t, self.log_filter_re.as_ref(), self.log_scroll, LOG_LINES)
            .iter()
            .map(|l| {
                let c = if l.text.contains("ERROR") {
                    herdr::RED
                } else if l.matched {
                    herdr::YELLOW
                } else {
                    herdr::DIM
                };
                div().text_color(rgb(c)).whitespace_nowrap().child(format!(
                    "{} {:>16}  {}",
                    clock(l.ts),
                    l.app,
                    l.text
                ))
            })
            .collect();
        window.request_animation_frame(); // labels fade and time moves every frame

        let (graph, timeline) = (self.graph.clone(), self.timeline.clone());
        let (zoom, pan) = (self.zoom, self.pan);
        let p = &self.player;
        let status = if paused {
            "PAUSED".to_string()
        } else if p.mode == Mode::Live {
            "LIVE".to_string()
        } else {
            format!("{:+.1}s", (t as f64 - span.1 as f64) / 1000.0)
        };
        let filter_invalid = !self.log_filter.is_empty() && self.log_filter_re.is_none();
        let filter_text = if self.log_filter.is_empty() {
            if self.log_editing {
                "filter: |".to_string()
            } else {
                "filter: none  (click or press /)".to_string()
            }
        } else if filter_invalid {
            format!("filter: {}  [invalid regex]", self.log_filter)
        } else {
            format!("filter: {}{}", self.log_filter, if self.log_editing { "|" } else { "" })
        };
        let filter_color = if filter_invalid {
            herdr::RED
        } else if self.log_editing {
            herdr::YELLOW
        } else {
            herdr::DIM
        };
        let playing = self.playing();
        div()
            .size_full()
            .flex()
            .flex_col()
            .pt(px(32.)) // the transparent titlebar's strip
            .bg(rgb(herdr::CANVAS))
            .text_color(rgb(herdr::FOREGROUND))
            .font_family(herdr::FONT)
            .text_sm()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, _| this.key(ev)))
            .child(
                div()
                    .flex_1()
                    .w_full()
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |b, _, window, cx| {
                                graph.set(b);
                                paint(scene, b.origin, zoom, pan, window, cx)
                            },
                        )
                        .size_full(),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &MouseDownEvent, _, _| {
                            let p = this.at(ev.position);
                            this.log_editing = false;
                            this.drag = None;
                            this.group_drag = None;
                            this.group_resize = None;
                            if let Some(hit) = this.state.hit(p) {
                                this.drag = Some(hit);
                            } else if let Some((i, resize)) = this.state.group_hit(p) {
                                if resize {
                                    this.group_resize = Some(i);
                                } else {
                                    let [x, y, ..] = this.state.groups()[i].rect;
                                    this.group_drag = Some((i, [p[0] - x, p[1] - y]));
                                }
                            }
                        }),
                    )
                    .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _, _| this.scroll(ev))),
            )
            .child(
                div()
                    .h(px(24.))
                    .px_2()
                    .flex()
                    .items_center()
                    .text_xs()
                    .bg(rgb(herdr::SURFACE))
                    .border_t_1()
                    .border_color(rgb(herdr::BORDER))
                    .text_color(rgb(filter_color))
                    .child(filter_text)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, _| {
                            this.log_editing = true;
                            window.focus(&this.focus);
                        }),
                    ),
            )
            .child(
                div()
                    .h(px(140.))
                    .px_2()
                    .py_1()
                    .overflow_hidden()
                    .text_xs()
                    .bg(rgb(herdr::SURFACE))
                    .border_t_1()
                    .border_color(rgb(herdr::BORDER))
                    .children(log)
                    .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _, _| {
                        let d = ev.delta.pixel_delta(px(20.0));
                        this.scroll_log(f32::from(d.y));
                    })),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .h(px(40.))
                    .bg(rgb(herdr::CANVAS))
                    .border_t_1()
                    .border_color(rgb(herdr::BORDER))
                    .child(button(
                        "play",
                        if playing { "■" } else { "▶" },
                        cx,
                        |v| v.toggle_play(),
                    ))
                    .child(
                        div()
                            .w(px(48.))
                            .text_xs()
                            .text_color(rgb(herdr::DIM))
                            .child(format!("{:.0}%", self.speed * 100.0)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .h(px(22.))
                            .child(
                                canvas(
                                    |_, _, _| {},
                                    move |b, _, window, _| {
                                        timeline.set(b);
                                        paint_timeline(b, &marks, cursor, window)
                                    },
                                )
                                .size_full(),
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, ev: &MouseDownEvent, _, _| {
                                    this.scrub = true;
                                    this.scrub_to(ev.position);
                                }),
                            ),
                    )
                    .child(
                        div()
                            .w(px(280.))
                            .text_color(rgb(if p.mode == Mode::Live { herdr::YELLOW } else { herdr::DIM }))
                            .child(format!("{} UTC  {status}  {:.0}%", clock(t), zoom * 100.0)),
                    ),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, _| {
                if this.scrub {
                    this.scrub_to(ev.position);
                    return;
                }
                let p = this.at(ev.position);
                if let Some(i) = this.group_resize {
                    let [x, y, ..] = this.state.groups()[i].rect;
                    this.state.resize_group(i, [p[0] - x, p[1] - y]);
                } else if let Some((i, grab)) = this.group_drag {
                    this.state.place_group(i, [p[0] - grab[0], p[1] - grab[1]]);
                } else if let Some((app, grab)) = &this.drag {
                    this.state.place(app, [p[0] - grab[0], p[1] - grab[1]]);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, _| {
                    this.scrub = false;
                    let moved = this.drag.take().is_some()
                        | this.group_drag.take().is_some()
                        | this.group_resize.take().is_some();
                    if moved
                        && let Err(e) = this.state.save()
                    {
                        eprintln!("saving layout: {e:#}");
                    }
                }),
            )
    }
}

fn main() -> anyhow::Result<()> {
    let (rx, state, replay_span) = k8s_viz::start()?;
    let (pan, zoom) = state.camera();
    Application::new().run(move |cx| {
        let display = cx.primary_display().map(|d| d.bounds()).unwrap_or_default();
        let opts = WindowOptions {
            focus: true,
            // opened at the full display size, so it fills the screen without entering macOS
            // fullscreen; `Maximized` calls zoom(), which toggles off when macOS restores a
            // previously zoomed window
            window_bounds: Some(WindowBounds::Windowed(display)),
            // transparent titlebar: the canvas color runs under the traffic lights, like Herdr's own window
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("k8s-viz".into()),
                appears_transparent: true,
                traffic_light_position: Some(point(px(12.), px(12.))),
            }),
            ..Default::default()
        };
        cx.open_window(opts, |window, cx| {
            cx.new(|cx| {
                let focus = cx.focus_handle();
                window.focus(&focus);
                let b = Bounds {
                    origin: point(px(0.), px(0.)),
                    size: window.viewport_size(),
                };
                Viz {
                    rx,
                    state,
                    player: replay_span.map_or_else(Player::default, |(first, _)| Player::at(first)),
                    last_frame: Instant::now(),
                    drag: None,
                    group_drag: None,
                    group_resize: None,
                    pan,
                    zoom,
                    speed: 1.0,
                    replay_span,
                    paused_at: None,
                    log_filter: String::new(),
                    log_filter_re: None,
                    log_editing: false,
                    log_scroll: 0,
                    scrub: false,
                    graph: Rc::new(Cell::new(b)),
                    timeline: Default::default(),
                    focus,
                }
            })
        })
        .unwrap();
        cx.on_window_closed(|cx| cx.quit()).detach();
        cx.activate(true);
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_keeps_the_point_under_the_cursor() {
        let (pan, zoom, cursor) = ([10.0, 20.0], 1.0, [100.0, 80.0]);
        let before = scene_at(cursor, pan, zoom);
        let (pan, zoom) = zoomed(pan, zoom, 2.0, cursor);
        let after = scene_at(cursor, pan, zoom);
        assert!((before[0] - after[0]).abs() < 1e-5 && (before[1] - after[1]).abs() < 1e-5);
        assert_eq!(zoom, 2.0);
    }

    #[test]
    fn zoom_is_clamped_and_reset_is_identity() {
        assert_eq!(zoomed([0.0, 0.0], 1.0, 100.0, [0.0, 0.0]).1, 4.0);
        assert_eq!(zoomed([0.0, 0.0], 1.0, 0.001, [0.0, 0.0]).1, 0.25);
        assert_eq!(scene_at([40.0, 20.0], [0.0, 0.0], 1.0), [40.0, 20.0]);
    }

    #[test]
    fn speed_steps_and_clamps() {
        let close = |a: f32, b: f32| (a - b).abs() < 1e-6;
        assert!(close(changed_speed(1.0, true), 1.1));
        assert!(close(changed_speed(1.0, false), 0.9));
        assert!(close(changed_speed(0.95, true), 1.05), "absolute 10% step, not multiplicative");
        assert_eq!(changed_speed(0.1, false), 0.1);
        assert_eq!(changed_speed(4.0, true), 4.0);
    }

    #[test]
    fn timeline_marks_are_bucketed() {
        let marks = bucket_marks([(1000, false), (1001, true), (2000, false)].into_iter(), (1000, 2000));
        assert_eq!(marks, [(0.0, true), (1.0, false)], "nearby events share a column and keep the error");
        let marks = bucket_marks((0..100_000).map(|i| (i, i == 50_000)), (0, 100_000));
        assert!(marks.len() <= TIMELINE_BUCKETS);
        assert!(marks.iter().any(|(_, error)| *error), "an error is not lost");
    }
}
