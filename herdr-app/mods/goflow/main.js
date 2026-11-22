import { View, div } from "gpui-kit";
import { v_flex, h_flex } from "gpui-base";
import {
  spaces,
  panes,
  focused,
  exec,
  appHome,
  theme,
  settings,
  props,
  closeOverlay,
} from "herdr";

const ROW = 26;
const SHOWN = 3; // columns drawn besides the preview; older ones scroll off left
const STEP = { j: 1, down: 1, k: -1, up: -1 };
// How a call is reached, shown before its name: [prefix, theme color].
const KIND = {
  call: ["", "foreground"],
  go: ["go ", "ansi2"],
  defer: ["defer ", "ansi3"],
  ref: ["&", "ansi6"], // passed as a value (a handler, a callback)
  impl: ["→ ", "ansi4"],
  main: ["", "foreground"],
  callback: ["&", "ansi6"],
  caller: ["← ", "foreground"],
};
// The block a call sits in (helper's Call.cond).
const COND = { err: "!", if: "?", loop: "↻" };
// Effect badge colors (helper's effects.go).
const EFFECT = { net: "ansi4", serve: "ansi4", db: "ansi5", fs: "ansi3", exec: "ansi1", env: "ansi6", chan: "ansi2", exit: "ansi1" };

// Same as gomap: the focused pane's cwd, else the space's folder.
function location() {
  const space = spaces().find((s) => s.active),
    f = focused();
  const pane = f?.pane ? panes().find((p) => p.pane === f.pane) : null;
  return pane?.cwd || f?.cwd || space?.folder;
}

// Entry → effects: the first column is where control comes in (mains, handlers
// and callbacks, goroutines); every other column is one func's calls in the
// order they run, with the effects (db, net, fs, …) each call can reach.
// j/k move, enter goes into the selected call, esc back a column (closes at the
// first), c lists the selected func's callers, e hides error branches (happy
// path), d keeps only what leads to a change on this branch, o opens in Zed.
// The column after the active one previews where enter leads.
export default class GoFlow extends View {
  init(_props, cx) {
    this.cols = [];
    this.height = 0;
    this.happy = false;
    this.changedOnly = false;
    this.handle = cx.focus_handle();
    this.load(cx);
    this.handle.focus();
    cx.timer.after(50, () => this.handle.focus());
  }

  load(cx) {
    const cwd = location();
    if (!cwd) return (this.error = "No folder");
    cx.spawn(async (cx) => {
      try {
        const r = await exec(`${appHome()}/mods/goflow/goflow`, [cwd]);
        if (r.code !== 0)
          throw new Error(r.stderr.trim() || `goflow exited ${r.code}`);
        this.data = JSON.parse(r.stdout);
        this.callers = {};
        for (const [from, f] of Object.entries(this.data.funcs))
          for (const c of f.calls) {
            if (!c.to) continue;
            const list = (this.callers[c.to] ??= []);
            if (!list.some((x) => x.to === from)) list.push({ to: from, kind: "caller" });
          }
        this.cols = [{ title: "entry points", items: this.data.entries, sel: 0, top: 0 }];
        if (!this.data.entries.length) this.error = `No entry points in ${this.data.root}`;
      } catch (e) {
        this.error = String(e.message ?? e);
      }
      cx.notify();
    });
  }

  fn(id) {
    return this.data.funcs[id];
  }

  column(id) {
    const f = this.fn(id);
    return { title: f.name, id, items: f.calls, sel: 0, top: 0 };
  }

  // What a column shows now: e and d filter its items.
  view(c) {
    return c.items.filter(
      (it) =>
        !(this.happy && it.cond === "err") &&
        (!this.changedOnly || (it.to && this.fn(it.to).toChanged)),
    );
  }

  active() {
    return this.cols.at(-1);
  }

  selected() {
    const c = this.active();
    return c && this.view(c)[c.sel];
  }

  // Calls that lead somewhere enter can go.
  deeper(it) {
    return it?.to && this.view({ items: this.fn(it.to).calls }).length;
  }

  fits() {
    return Math.max(1, Math.floor(this.height / ROW));
  }

  move(by, c = this.active()) {
    const n = c ? this.view(c).length : 0;
    if (!n) return;
    c.sel = Math.max(0, Math.min(n - 1, c.sel + by));
    if (c.sel < c.top) c.top = c.sel;
    else if (c.sel >= c.top + this.fits()) c.top = c.sel - this.fits() + 1;
  }

  // After e or d: every column's selection back inside what it shows.
  toggle(flag) {
    this[flag] = !this[flag];
    for (const c of this.cols) {
      c.top = 0;
      this.move(0, c);
    }
  }

  enter() {
    const it = this.selected();
    if (this.deeper(it)) this.cols.push(this.column(it.to));
  }

  showCallers() {
    const it = this.selected();
    if (!it?.to) return;
    const items = this.callers[it.to] ?? [];
    if (items.length)
      this.cols.push({ title: `callers of ${this.fn(it.to).name}`, items, sel: 0, top: 0 });
  }

  back() {
    if (this.cols.length > 1) this.cols.pop();
    else closeOverlay(props().overlay);
  }

  // A func opens at its definition, an effect at the line in the func that has it.
  open() {
    const it = this.selected(),
      c = this.active();
    const at = it?.to ? this.fn(it.to) : c?.id && { file: this.fn(c.id).file, line: it?.line };
    if (!at?.line) return;
    // Through a login shell: the app's PATH has no /usr/local/bin (see gomap).
    exec("/bin/zsh", ["-lc", 'exec zed "$0"', `${this.data.root}/${at.file}:${at.line}`]);
  }

  key(e, cx) {
    const m = e.modifiers;
    if (e.key === "escape") this.back();
    else if (m.control && (e.key === "d" || e.key === "u"))
      this.move(Math.max(1, Math.floor(this.fits() / 2)) * (e.key === "d" ? 1 : -1));
    else if (m.control || m.platform || m.alt) return;
    else if (STEP[e.key]) this.move(STEP[e.key]);
    else if (e.key === "enter" || e.key === "l" || e.key === "right") this.enter();
    else if (e.key === "h" || e.key === "left") this.cols.length > 1 && this.cols.pop();
    else if (e.key === "c") this.showCallers();
    else if (e.key === "e") this.toggle("happy");
    else if (e.key === "d") this.toggle("changedOnly");
    else if (e.key === "o") this.open();
    else return;
    cx.stop_propagation();
    cx.notify();
  }

  badges(list, t) {
    return h_flex()
      .flex_none()
      .gap(4)
      .children(list.map((e) => div().text_size(11).text_color(t[EFFECT[e]] ?? t.dim).child(e)));
  }

  // Column ci of cols (preview: the active selection's calls, not navigable).
  columnView(c, ci, t, preview) {
    const isActive = ci === this.cols.length - 1;
    const items = this.view(c);
    const rows = items.slice(c.top, c.top + this.fits() + 1);
    return v_flex()
      .id(`col-${ci}`)
      .flex_1()
      .min_w(0)
      .h_full()
      .border_r(1)
      .border_color(t.border)
      .when(preview, (el) => el.opacity(0.55))
      .child(
        div()
          .h(ROW)
          .flex_none()
          .px(10)
          .pt(4)
          .truncate()
          .font_semibold()
          .text_color(isActive ? t.accent : t.dim)
          .child(c.title),
      )
      .children(
        rows.map((it, k) => {
          const i = c.top + k,
            f = it.to && this.fn(it.to),
            [pre, color] = KIND[it.kind] ?? KIND.call,
            on = !preview && i === c.sel,
            reach = f ? f.reach : [it.effect],
            // Plumbing: no effects anywhere below it.
            dim = f && !f.reach.length;
          return h_flex()
            .id(`r-${ci}-${i}`)
            .h(ROW)
            .flex_none()
            .px(10)
            .gap(6)
            .items_center()
            .cursor_pointer()
            .when(on && isActive, (el) => el.bg(t.selected))
            .when(on && !isActive, (el) => el.bg(t.hover)) // the trail back to the entry
            .when(!on, (el) => el.hover((s) => s.bg(t.hover)))
            .on_mouse_down("left", (e, cx) => {
              if (preview) return;
              this.cols.length = ci + 1;
              c.sel = i;
              if (e.click_count === 2) this.enter();
              cx.notify();
            })
            .child(
              div()
                .w(10)
                .flex_none()
                .text_color(it.cond === "err" ? t.ansi1 : t.dim)
                .child(COND[it.cond] ?? ""),
            )
            .child(
              div()
                .min_w(0)
                .flex_1()
                .truncate()
                .text_color(f ? (dim ? t.dim : t[color] ?? t.foreground) : t[EFFECT[it.effect]] ?? t.dim)
                .child(
                  f
                    ? pre + f.name + (f.iface ? "  (iface)" : "") + (it.via ? `  via ${it.via}` : "")
                    : it.label,
                ),
            )
            .child(this.badges(reach, t))
            .child(
              div()
                .w(8)
                .flex_none()
                .text_color(t.ansi3)
                .child(f?.changed ? "●" : f?.toChanged ? "◦" : ""),
            )
            .child(
              div()
                .w(8)
                .flex_none()
                .text_color(t.dim)
                .child(this.deeper(it) ? "▸" : ""),
            );
        }),
      );
  }

  header(t) {
    const crumbs = this.cols.map((c) => c.title.split(".").pop()).join(" › ");
    const flag = (on, label) => div().flex_none().text_color(on ? t.accent : t.dim).child(label);
    return h_flex()
      .h(34)
      .flex_none()
      .px(12)
      .gap(12)
      .items_center()
      .border_b(1)
      .border_color(t.border)
      .child(div().flex_1().min_w(0).truncate().text_color(t.foreground).child(crumbs))
      .child(flag(this.happy, "E happy path"))
      .child(flag(this.changedOnly, this.data?.base ? `D changed vs ${this.data.base}` : "D changed (no git)"))
      .child(
        div()
          .flex_none()
          .text_size(11)
          .text_color(t.dim)
          .child("enter deeper · esc back · c callers · o open"),
      );
  }

  // The selected row explained: doc line, where it is, its own effects.
  detail(t) {
    const it = this.selected(),
      c = this.active();
    if (!it) return div();
    const f = it.to && this.fn(it.to);
    const where = f ? `${f.file}:${f.line}` : c?.id ? `${this.fn(c.id).file}:${it.line}` : "";
    return v_flex()
      .flex_none()
      .px(12)
      .py(6)
      .gap(2)
      .border_t(1)
      .border_color(t.border)
      .child(
        div()
          .truncate()
          .text_color(t.foreground)
          .child(f ? f.doc || f.name : `${it.effect}: ${it.label}`),
      )
      .child(
        h_flex()
          .gap(12)
          .text_size(11)
          .text_color(t.dim)
          .child(where)
          .when(Boolean(f?.effects.length), (el) => el.child("does: ").child(this.badges(f.effects, t)))
          .when(Boolean(f?.reach.length), (el) => el.child("reaches: ").child(this.badges(f.reach, t)))
          .when(Boolean(f?.changed), (el) => el.child(div().text_color(t.ansi3).child("● changed"))),
      );
  }

  render() {
    const t = theme();
    const it = this.selected();
    const next = this.deeper(it) ? this.column(it.to) : null;
    const shown = this.cols.slice(-SHOWN);
    const from = this.cols.length - shown.length;
    const body = h_flex()
      .id("goflow-cols")
      .flex_1()
      .min_h(0)
      .overflow_hidden()
      .on_size_change((size, cx) => {
        this.height = size.height - ROW; // less the column title
        cx.notify();
      })
      .children(shown.map((c, k) => this.columnView(c, from + k, t, false)))
      .when(Boolean(next), (el) => el.child(this.columnView(next, this.cols.length, t, true)))
      .when(!next && this.cols.length > 0, (el) => el.child(div().flex_1()))
      .when(!this.cols.length || this.error, (el) =>
        el.child(
          div()
            .p(16)
            .text_color(this.error ? t.ansi1 : t.dim)
            .child(this.error ?? "Loading…"),
        ),
      );
    const panel = v_flex()
      .id("goflow")
      .w("85%")
      .h("85%")
      .rounded(10)
      .border_1()
      .border_color(t.border)
      .overflow_hidden()
      .on_mouse_down("left", (_e, cx) => cx.stop_propagation())
      .bg(t.surface)
      .text_size(12.5)
      .font_family(settings().font_family ?? "JetBrains Mono")
      .track_focus(this.handle)
      .on_key_down((e, cx) => this.key(e, cx))
      .child(this.header(t))
      .child(body)
      .child(this.detail(t));
    // A window overlay like gomap: it draws its own dim, a click there closes.
    return div()
      .id("dim")
      .size_full()
      .flex()
      .items_center()
      .justify_center()
      .bg("#00000066")
      .on_mouse_down("left", (_e, cx) => {
        cx.stop_propagation();
        closeOverlay(props().overlay);
      })
      .child(panel);
  }
}
