use gpui::{
    App, Application, Bounds, Context, Hsla, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels, Point, Render, SharedString, TextRun, Window, WindowOptions,
    canvas, div, font, point, prelude::*, px, quad, rgb, size,
};
use k8s_viz::{Msg, POD_SIZE, Pt, Scene, State};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::mpsc;

struct Viz {
    rx: mpsc::Receiver<Msg>,
    state: State,
    /// app being dragged and where it was grabbed, relative to the box center
    drag: Option<(String, Pt)>,
    /// canvas origin from the last paint, to turn window coords into scene coords
    origin: Rc<Cell<Point<Pixels>>>,
}

impl Viz {
    fn at(&self, p: Point<Pixels>) -> Pt {
        let o = self.origin.get();
        [f32::from(p.x - o.x), f32::from(p.y - o.y)]
    }
}

fn color(hex: u32, alpha: f32) -> Hsla {
    let mut c = rgb(hex);
    c.a = alpha;
    c.into()
}

fn line(path: &[Pt], o: Point<Pixels>, c: Hsla, window: &mut Window) {
    let mut b = PathBuilder::stroke(px(2.));
    b.move_to(o + point(px(path[0][0]), px(path[0][1])));
    for p in &path[1..] {
        b.line_to(o + point(px(p[0]), px(p[1])));
    }
    if let Ok(p) = b.build() {
        window.paint_path(p, c);
    }
}

/// Centered horizontally on `at`; `below` means `at` is the text's top, else its bottom.
fn text(s: &str, at: Pt, below: bool, size: f32, c: Hsla, o: Point<Pixels>, window: &mut Window, cx: &mut App) {
    let run = TextRun { len: s.len(), font: font("Menlo"), color: c, background_color: None, underline: None, strikethrough: None };
    let shaped = window.text_system().shape_line(SharedString::from(s.to_string()), px(size), &[run], None);
    let h = size * 1.3;
    let y = if below { at[1] } else { at[1] - h };
    let origin = o + point(px(at[0]) - shaped.width / 2.0, px(y));
    shaped.paint(origin, px(h), window, cx).ok();
}

fn paint(s: Scene, o: Point<Pixels>, window: &mut Window, cx: &mut App) {
    for (a, b, active) in s.arrows {
        let c = if active { color(0xffff00, 1.0) } else { color(0x888888, 1.0) };
        line(&[a, b], o, c, window);
        // arrowhead: two short strokes back from the tip, ±0.5 rad
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let ang = dy.atan2(dx);
        for side in [-0.5f32, 0.5] {
            let t = ang + std::f32::consts::PI + side;
            line(&[b, [b[0] + 12.0 * t.cos(), b[1] + 12.0 * t.sin()]], o, c, window);
        }
    }
    for (c, name) in &s.boxes {
        let origin = o + point(px(c[0] - POD_SIZE[0] / 2.0), px(c[1] - POD_SIZE[1] / 2.0));
        let bounds = Bounds { origin, size: size(px(POD_SIZE[0]), px(POD_SIZE[1])) };
        window.paint_quad(quad(bounds, px(6.), rgb(0x283c5a), px(1.5), rgb(0xadd8e6), Default::default()));
        text(name, [c[0], c[1] + 9.0], false, 14.0, color(0xffffff, 1.0), o, window, cx);
    }
    for l in &s.labels {
        text(&l.text, l.at, l.below, 13.0, color(l.rgb, l.alpha), o, window, cx);
    }
}

impl Render for Viz {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        while let Ok(msg) = self.rx.try_recv() {
            self.state.apply(msg);
        }
        let vp = window.viewport_size();
        let scene = self.state.scene(f32::from(vp.width), f32::from(vp.height));
        window.request_animation_frame(); // labels fade every frame
        let origin = self.origin.clone();
        div()
            .size_full()
            .bg(rgb(0x0b0b0b))
            .child(
                canvas(|_, _, _| {}, move |b, _, window, cx| {
                    origin.set(b.origin);
                    paint(scene, b.origin, window, cx)
                })
                .size_full(),
            )
            .on_mouse_down(MouseButton::Left, cx.listener(|this, ev: &MouseDownEvent, _, _| this.drag = this.state.hit(this.at(ev.position))))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, _| {
                if let Some((app, grab)) = &this.drag {
                    let p = this.at(ev.position);
                    this.state.place(app, [p[0] - grab[0], p[1] - grab[1]]);
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, _| {
                if this.drag.take().is_some() && let Err(e) = this.state.save() {
                    eprintln!("saving layout: {e:#}");
                }
            }))
    }
}

fn main() -> anyhow::Result<()> {
    let (rx, state) = k8s_viz::start()?;
    Application::new().run(move |cx| {
        cx.open_window(WindowOptions { focus: true, titlebar: Some(gpui::TitlebarOptions { title: Some("k8s-viz".into()), ..Default::default() }), ..Default::default() }, |_, cx| cx.new(|_| Viz { rx, state, drag: None, origin: Default::default() }))
            .unwrap();
        cx.on_window_closed(|cx| cx.quit()).detach();
        cx.activate(true);
    });
    Ok(())
}
