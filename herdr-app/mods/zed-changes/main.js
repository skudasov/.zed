// Uncommitted changes in the focused pane's repo (HEAD → working tree):
// files on the left, unified diff on the right, line comments sent to the
// agent in this tab. keys.json: "cmd-2": "mod.open:zed-changes".
//   Files: j/k file · Enter/l into its diff · Esc close
//   Diff:  j/k line · ctrl-d/u half page · v comment the line · Esc/h files
//   Comment: Enter save · Esc cancel · Shift+Enter send all notes
// Notes live in memory until sent; closing the window drops them.
import { View, div } from "gpui-kit";
import {
  v_flex,
  h_flex,
  InputState,
  Input,
  Scrollbar,
  ScrollHandle,
  v_virtual_list,
  VirtualListScrollHandle,
} from "gpui-base";
import {
  spaces,
  panes,
  focused,
  agents,
  exec,
  hc,
  notify,
  readTextFile,
  watchFolder,
  theme,
  settings,
  props,
  closeOverlay,
} from "herdr";
import { parseDiff, anchor } from "./diff.js";

// Fit the strip overlay/main.swift leaves visible: below the 38px tab bar, above the
// bottom 156px (Claude's status rows, prompt, footer). Presses on the margins don't drag it.
const margin = (h) => div().h(h).flex_none().on_mouse_down("left", (_e, cx) => cx.stop_propagation());
const fit = (panel) => v_flex().size_full().child(margin(38)).child(panel).child(margin(156));

function location() {
  const space = spaces().find((s) => s.active),
    f = focused();
  const pane = f?.pane ? panes().find((p) => p.pane === f.pane) : null;
  const on =
    f?.pane === null
      ? f.terminal?.includes("/")
        ? f.terminal.split("/")[0]
        : null
      : (space?.machine ?? null);
  return { cwd: pane?.cwd || f?.cwd || space?.folder, on };
}
const key = () => JSON.stringify(location());
// Reads write nothing under .git (no index refresh or lock, no fsmonitor cookie):
// the folder watch would see it, and every refresh would start the next one.
const READ = ["--no-optional-locks", "-c", "core.fsmonitor=false", "-c", "diff.autoRefreshIndex=false"];
const countLines = (text) => (text ? text.split("\n").length - Number(text.endsWith("\n")) : 0);
const ROW = 20,
  NOTE_H = 24,
  FILE_H = 26,
  MAX_LINES = 3000,
  MAX_FILES = 1000;
// Translucent tints of the theme's own colors, so the diff follows the theme.
const tint = (color, alpha) => color.slice(0, 7) + alpha;
const palette = (t) => ({
  "+": { row: tint(t.ansi2, "22"), gutter: tint(t.ansi2, "40"), fg: t.ansi2 },
  "-": { row: tint(t.ansi1, "24"), gutter: tint(t.ansi1, "40"), fg: t.ansi1 },
  cursor: tint(t.ansi4, "40"),
  note: { bg: tint(t.ansi4, "1a"), bar: t.ansi4 },
});
const statusColor = (s, t) => (s === "A" ? t.ansi2 : s === "M" ? t.blocked : s === "U" ? t.ansi3 : t.ansi1);

// The agent in the tab under this dialog: the focused one, else the latest.
function target() {
  const tab = focused()?.tab;
  const here = agents().filter((a) => a.tab === tab);
  return here.find((a) => a.focused) ?? here.sort((a, b) => b.seq - a.seq)[0] ?? null;
}

function format(root, notes) {
  const out = [`Review comments on uncommitted changes in ${root} (old = HEAD, new = working tree):`];
  for (const n of notes) out.push("", `${n.path}:${n.line} (${n.side}):`, "```", n.code, "```", n.comment);
  return out.join("\n");
}

export default class Changes extends View {
  init(_props, cx) {
    this.files = [];
    this.rows = [];
    this.notes = [];
    this.cursor = 0; // row index in this.rows
    this.sel = null; // row index waiting for a comment
    this.handle = cx.focus_handle();
    this.scroll = VirtualListScrollHandle.new();
    this.fileScroll = ScrollHandle.new();
    this.input = InputState.new({ placeholder: "Comment · Enter save · Esc cancel" });
    this.input.on("submit", (_e, cx) => this.save(cx));
    this.input.on("focus", (_e, cx) => {
      this.typing = true;
      cx.notify();
    });
    this.input.on("blur", (_e, cx) => {
      this.typing = false;
      cx.notify();
    });
    this.refresh(cx);
    cx.timer.every(10000, (cx) => this.refresh(cx));
    // A window overlay does not take the keyboard by itself.
    this.handle.focus();
    cx.timer.after(50, () => this.handle.focus());
  }

  watch(root, cx) {
    if (this.on || this.watched === root) return;
    this.watched = root;
    cx.spawn(async (cx) => {
      try {
        while (this.watched === root) {
          await watchFolder(root);
          if (this.watched === root) this.refresh(cx);
        }
      } catch {
        this.watched = null;
      }
    });
  }

  refresh(cx) {
    // A change seen mid-load runs one more refresh after it, not never.
    if (this.loading || this.sending) return void (this.again = true);
    const { cwd, on } = location(),
      context = key();
    if (context !== this.context) {
      this.context = context;
      this.root = null;
      this.files = [];
      this.open = null;
      this.setLines([]);
      this.error = null;
      this.note = null;
      this.watched = null;
      this.limited = false;
    }
    if (!cwd) return;
    this.loading = true;
    this.again = false;
    cx.spawn(async (cx) => {
      try {
        const top = await exec("git", ["rev-parse", "--show-toplevel"], { cwd, on });
        if (key() !== context) return;
        if (top.code !== 0) {
          this.root = null;
          this.files = [];
          this.open = null;
          this.setLines([]);
          this.error = "Not a git repository";
          return;
        }
        const root = top.stdout.trim(),
          git = (args) => exec("git", [...READ, ...args], { cwd: root, on });
        const status = await git(["status", "--porcelain=v1", "-z", "--no-renames", "--untracked-files=all"]);
        if (status.code !== 0) throw new Error(status.stderr);
        const head = await git(["rev-parse", "--verify", "HEAD"]);
        const stats = {};
        const results =
          head.code === 0
            ? [await git(["diff", "HEAD", "--numstat", "-z", "--no-renames"])]
            : [
                await git(["diff", "--cached", "--numstat", "-z", "--no-renames"]),
                await git(["diff", "--numstat", "-z", "--no-renames"]),
              ];
        for (const result of results) {
          if (result.code !== 0) throw new Error(result.stderr);
          for (const entry of result.stdout.split("\0")) {
            const [a, d, ...parts] = entry.split("\t");
            if (!parts.length) continue;
            const path = parts.join("\t"),
              old = stats[path] ?? { add: 0, del: 0 };
            stats[path] = { add: old.add + (Number(a) || 0), del: old.del + (Number(d) || 0), binary: a === "-" };
          }
        }
        const entries = status.stdout.split("\0").filter(Boolean);
        const files = entries.slice(0, MAX_FILES).map((entry) => {
          const xy = entry.slice(0, 2),
            path = entry.slice(3),
            fresh = xy === "??";
          const s =
            xy.includes("U") || xy === "AA" || xy === "DD"
              ? "U"
              : xy.includes("D")
                ? "D"
                : fresh || xy.includes("A")
                  ? "A"
                  : "M";
          // Untracked files have no numstat: keep the count load() found.
          const known = fresh && this.files.find((f) => f.path === path);
          return { path, status: s, fresh, ...(stats[path] ?? { add: known ? known.add : 0, del: 0 }) };
        });
        files.sort((a, b) => a.path.localeCompare(b.path));
        if (key() !== context) return;
        this.root = root;
        this.on = on;
        this.hasHead = head.code === 0;
        this.files = files;
        this.limited = entries.length > MAX_FILES;
        this.error = null;
        this.watch(root, cx);
        if (this.open && !files.some((f) => f.path === this.open)) {
          this.open = null;
          this.setLines([]);
        }
        if (!this.open && files.length) this.open = files[0].path;
        // Typing a comment keeps its rows: don't reload under it.
        if (this.open && this.sel === null) {
          try {
            await this.load(this.open, context);
          } catch {
            if (key() === context) this.setLines(["Cannot preview this diff (too large or unreadable)"]);
          }
        }
      } catch (e) {
        if (key() === context) this.error = String(e.message ?? e);
      } finally {
        this.loading = false;
        cx.notify();
        if (this.again) this.refresh(cx);
      }
    });
  }

  async load(path, context) {
    const file = this.files.find((f) => f.path === path),
      root = this.root,
      on = this.on;
    if (!file) return;
    let lines;
    if (file.fresh || (!this.hasHead && file.status === "A")) {
      const text = await readTextFile(`${root}/${path}`, { on }).catch(() => null);
      if (text === null) lines = ["Cannot preview this file (binary, too large, or unreadable)"];
      else if (text.includes("\0")) lines = ["Binary file · no text diff"];
      else {
        file.add = countLines(text);
        lines = [
          `@@ -0,0 +1,${file.add} @@`,
          ...text
            .replace(/\n$/, "")
            .split("\n", MAX_LINES + 1)
            .map((l) => `+${l}`),
        ];
      }
    } else {
      const r = await exec(
        "git",
        [...READ, "diff", ...(this.hasHead ? ["HEAD"] : []), "--no-ext-diff", "--no-textconv", "--no-color", "--", path],
        { cwd: root, on },
      );
      if (r.code !== 0) throw new Error(r.stderr);
      const all = r.stdout.replace(/\n$/, "").split("\n"),
        first = all.findIndex((l) => l.startsWith("@@"));
      lines = first < 0 ? [file.binary ? "Binary file changed" : "No text diff available"] : all.slice(first);
    }
    if (lines.length > MAX_LINES)
      lines = [...lines.slice(0, MAX_LINES), `… ${lines.length - MAX_LINES}+ more lines not shown`];
    if (key() === context && this.open === path) this.setLines(lines);
  }

  setLines(lines) {
    this.rows = parseDiff(lines);
    this.cursor = this.landing(Math.min(this.cursor, this.rows.length - 1), 1);
  }

  // Nearest code row from i going dir, else the other way; 0 if none.
  landing(i, dir) {
    for (let j = i; j >= 0 && j < this.rows.length; j += dir) if (!this.rows[j].head) return j;
    for (let j = i; j >= 0 && j < this.rows.length; j -= dir) if (!this.rows[j].head) return j;
    return 0;
  }

  pick(path, cx) {
    const i = this.files.findIndex((f) => f.path === path);
    if (i >= 0) this.fileScroll.scroll_to_item(i);
    if (this.open === path) return;
    this.open = path;
    this.cursor = 0;
    this.sel = null;
    this.note = null;
    this.setLines([]);
    this.scroll.scroll_to_item(0);
    const context = this.context;
    cx.spawn(async (cx) => {
      try {
        await this.load(path, context);
      } catch (e) {
        if (key() === context && this.open === path) this.note = `Cannot preview this diff: ${e.message ?? e}`;
      }
      cx.notify();
    });
    cx.notify();
  }

  // j/k: next/previous changed file, wrapping.
  step(by, cx) {
    const n = this.files.length;
    if (!n) return;
    const i = this.files.findIndex((f) => f.path === this.open);
    this.pick(this.files[i < 0 ? (by > 0 ? 0 : n - 1) : (i + by + n) % n].path, cx);
  }

  move(by, cx) {
    if (!this.rows.length) return;
    const last = this.rows.length - 1;
    this.cursor = this.landing(Math.max(0, Math.min(last, this.cursor + by)), by < 0 ? -1 : 1);
    this.scroll.scroll_to_item(this.view?.at[this.cursor] ?? this.cursor, Math.abs(by) > 1 ? "center" : "top");
    cx.notify();
  }

  half() {
    return Math.floor(this.scroll.viewport_size().height / ROW / 2) || 15; // 0 before first layout
  }

  comment(cx) {
    const r = this.rows[this.cursor];
    if (!r || r.head) return;
    this.sel = this.cursor;
    this.input.set_value("");
    this.input.focus();
    cx.notify();
  }

  cancel() {
    this.sel = null;
    this.input.set_value("");
    this.handle.focus();
  }

  save(cx) {
    const comment = this.input.value().trim(),
      r = this.rows[this.sel];
    if (!r || !comment) return;
    this.notes.push({ path: this.open, ...anchor(r), code: r.text, comment });
    this.cancel();
    cx.notify();
  }

  send(cx) {
    if (this.sel !== null) this.save(cx);
    if (!this.notes.length || this.sending) return;
    const agent = target();
    if (!agent) {
      this.note = "No agent in this tab; notes kept";
      return cx.notify();
    }
    const notes = this.notes.slice();
    this.sending = true;
    this.note = `Sending ${notes.length} note(s) to ${agent.title || agent.address}…`;
    cx.spawn(async (cx) => {
      try {
        // No --if idle: a busy agent (Claude Code) queues what is typed.
        const r = await hc(["send", agent.address, format(this.root, notes)]);
        if (r.code !== 0) throw new Error((r.stderr || r.stdout).trim() || `exit ${r.code}`);
        this.notes = this.notes.filter((n) => !notes.includes(n));
        this.note = `Sent ${notes.length} note(s) to ${agent.address}`;
        notify({ title: "Review sent", body: this.note, level: "info", timeout: 3000 });
      } catch (e) {
        this.note = `Not sent, notes kept: ${e.message ?? e}`;
        notify({ title: "Review not sent", body: this.note, level: "error" });
      } finally {
        this.sending = false;
        cx.notify();
      }
    });
    cx.notify();
  }

  onKey(e, cx) {
    const k = e.keystroke;
    const done = () => {
      cx.stop_propagation();
      cx.notify();
    };
    if (k === "shift-enter") return (this.send(cx), done());
    if (k === "escape" && (this.typing || this.sel !== null)) return (this.cancel(), done());
    if (this.typing) return;
    const intoDiff = () => {
      if (!this.rows.length) return;
      this.inDiff = true;
      this.move(0, cx);
    };
    const act = !this.inDiff
      ? {
          j: () => this.step(1, cx),
          k: () => this.step(-1, cx),
          down: () => this.step(1, cx),
          up: () => this.step(-1, cx),
          enter: intoDiff,
          l: intoDiff,
          right: intoDiff,
          escape: () => closeOverlay(props().overlay),
        }[k]
      : {
          j: () => this.move(1, cx),
          k: () => this.move(-1, cx),
          down: () => this.move(1, cx),
          up: () => this.move(-1, cx),
          "ctrl-d": () => this.move(this.half(), cx),
          "ctrl-u": () => this.move(-this.half(), cx),
          v: () => this.comment(cx),
          enter: () => this.comment(cx),
          escape: () => (this.inDiff = false),
          h: () => (this.inDiff = false),
          left: () => (this.inDiff = false),
        }[k];
    if (act) {
      act();
      done();
    }
  }

  // Diff rows with each note's card after its line, and where each row
  // landed (for scrolling). Notes whose line is gone just don't show.
  buildView() {
    const mine = this.notes.filter((n) => n.path === this.open);
    const view = [],
      at = [];
    this.rows.forEach((r, i) => {
      at[i] = view.length;
      view.push({ i });
      if (r.head) return;
      const a = anchor(r);
      for (const note of mine) if (note.side === a.side && note.line === a.line) view.push({ note });
    });
    return { view, at };
  }

  diffRow(i, t, c) {
    const r = this.rows[i];
    if (r.head)
      return div()
        .w_full()
        .h(ROW)
        .px(12)
        .flex()
        .items_center()
        .bg(t.raised)
        .text_color(t.dim)
        .truncate()
        .child(r.head);
    const tone = c[r.kind],
      at = this.inDiff && this.cursor === i,
      picked = this.sel === i;
    const num = (n) => div().w(36).pr(6).text_right().child(n === undefined ? "" : String(n));
    return h_flex()
      .w_full()
      .h(ROW)
      .when(Boolean(tone) || at || picked, (e) => e.bg(at || picked ? c.cursor : tone.row))
      .child(
        h_flex()
          .h_full()
          .flex_none()
          .items_center()
          .text_color(tone ? tone.fg : t.dim)
          .when(Boolean(tone) && !at && !picked, (e) => e.bg(tone.gutter))
          .child(num(r.o))
          .child(num(r.n)),
      )
      .child(div().w(18).flex_none().text_center().text_color(tone ? tone.fg : t.dim).child(r.kind.trim()))
      .child(div().flex_1().min_w(0).truncate().child(r.text || " "));
  }

  noteRow(n, t, c) {
    return h_flex()
      .w_full()
      .h(NOTE_H)
      .pl(90)
      .pr(10)
      .gap(8)
      .items_center()
      .bg(c.note.bg)
      .border_l(3)
      .border_color(c.note.bar)
      .text_color(t.foreground)
      .child(div().text_color(c.note.bar).child("✎"))
      .child(div().flex_1().min_w(0).truncate().child(n.comment));
  }

  fileRow(f, t) {
    const parts = f.path.split("/"),
      name = parts.pop(),
      noted = this.notes.filter((n) => n.path === f.path).length,
      open = this.open === f.path;
    return h_flex()
      .id(`change-${f.path}`)
      .h(FILE_H)
      .flex_none()
      .px(8)
      .gap(6)
      .items_center()
      .rounded(6)
      .cursor_pointer()
      .when(open, (e) => e.bg(t.selected))
      .when(open && !this.inDiff, (e) => e.border_1().border_color(t.accent))
      .hover((s) => s.bg(t.hover))
      .on_click((_e, cx) => {
        this.inDiff = false;
        this.pick(f.path, cx);
      })
      .child(div().w(12).flex_none().text_size(11).text_color(statusColor(f.status, t)).child(f.status))
      .child(
        h_flex()
          .flex_1()
          .min_w(0)
          .gap(6)
          .child(div().flex_none().max_w(200).truncate().child(name))
          .when(parts.length > 0, (e) =>
            e.child(div().flex_1().min_w(0).truncate().text_size(11).text_color(t.dim).child(parts.join("/"))),
          ),
      )
      .when(noted > 0, (e) => e.child(div().text_size(11).text_color(t.accent).child(`✎${noted}`)))
      .when(f.add > 0, (e) => e.child(div().text_size(11).text_color(t.ansi2).child(`+${f.add}`)))
      .when(f.del > 0, (e) => e.child(div().text_size(11).text_color(t.ansi1).child(`−${f.del}`)));
  }

  render(cx) {
    if (key() !== this.context) this.refresh(cx);
    this.view = this.buildView();
    const view = this.view.view,
      t = theme(),
      c = palette(t),
      add = this.files.reduce((n, f) => n + f.add, 0),
      del = this.files.reduce((n, f) => n + f.del, 0);
    const hint =
      this.sel !== null
        ? "Enter save · Esc cancel · ⇧Enter send"
        : this.inDiff
          ? "j/k ^d/^u · v comment · h files · ⇧Enter send"
          : "j/k file · l diff · Esc close";
    const empty =
      this.error ||
      (this.loading && !this.root ? "Loading changes…" : this.root ? "No uncommitted changes" : "No folder");

    const header = h_flex()
      .h(40)
      .flex_none()
      .px(14)
      .gap(8)
      .items_center()
      .border_b(1)
      .border_color(t.border)
      .child(div().font_semibold().child("Changes"))
      .child(div().text_size(11).text_color(t.muted).child(`${this.files.length} files`))
      .child(div().text_size(11).text_color(t.ansi2).child(`+${add}`))
      .child(div().text_size(11).text_color(t.ansi1).child(`−${del}`))
      .child(div().flex_1())
      .child(div().text_size(11).text_color(t.dim).child(hint))
      .when(this.notes.length > 0, (e) =>
        e.child(
          h_flex()
            .id("notes")
            .px(6)
            .py(1)
            .rounded(4)
            .bg(t.accent)
            .text_color(t.accent_foreground)
            .text_size(11)
            .cursor_pointer()
            .on_click((_e, cx) => {
              this.notes = [];
              this.note = "Notes cleared";
              cx.notify();
            })
            .child(`${this.notes.length} note${this.notes.length > 1 ? "s" : ""} ×`),
        ),
      );

    const sidebar = v_flex()
      .w(300)
      .flex_none()
      .h_full()
      .min_h(0)
      .border_r(1)
      .border_color(t.border)
      .child(
        // Direct children are only file rows: fileScroll.scroll_to_item counts them.
        v_flex()
          .id("changes-files")
          .flex_1()
          .min_h(0)
          .p(6)
          .overflow_y_scrollbar()
          .track_scroll(this.fileScroll)
          .children(
            this.files.length
              ? this.files.map((f) => this.fileRow(f, t))
              : [div().p(6).text_color(t.dim).child(empty)],
          ),
      )
      .when(this.limited, (e) =>
        e.child(div().px(12).py(4).text_size(11).text_color(t.dim).child(`Showing the first ${MAX_FILES} files`)),
      );

    const diff = v_flex()
      .flex_1()
      .min_w(0)
      .h_full()
      .min_h(0)
      .child(
        h_flex()
          .h(28)
          .flex_none()
          .px(12)
          .items_center()
          .border_b(1)
          .border_color(t.border)
          .text_size(12)
          .text_color(this.inDiff ? t.foreground : t.muted)
          .child(div().flex_1().min_w(0).truncate().child(this.open ?? "")),
      )
      .child(
        div()
          .flex_1()
          .w_full()
          .min_h(0)
          .relative()
          .font_family(settings().font_family ?? "JetBrains Mono")
          .text_size(11)
          .child(
            v_virtual_list(
              "changes-diff",
              view.length,
              view.map((v) => (v.note ? NOTE_H : ROW)),
              (j) => (view[j].note ? `n${j}` : String(view[j].i)),
              (range) => {
                const out = [];
                for (let j = range.start; j < range.end; j++)
                  out.push(view[j].note ? this.noteRow(view[j].note, t, c) : this.diffRow(view[j].i, t, c));
                return out;
              },
            )
              .track_scroll(this.scroll)
              // A click moves the cursor there; v comments it.
              .on_item_click((k, cx) => {
                if (k.startsWith("n") || this.sel !== null) return;
                const row = +k;
                if (!this.rows[row] || this.rows[row].head) return;
                this.cursor = row;
                this.inDiff = true;
                this.handle.focus();
                cx.notify();
              })
              .size_full(),
          )
          .child(Scrollbar.vertical("changes-diff").viewport_from_layout().absolute().inset_0()),
      )
      .when(this.sel !== null, (e) =>
        e.child(
          div()
            .flex_none()
            .p(8)
            .border_t(1)
            .border_color(t.border)
            .child(
              div()
                .id("comment")
                .h(30)
                .px(10)
                .flex()
                .items_center()
                .rounded(6)
                .border_1()
                .border_color(this.typing ? t.accent : t.border)
                .cursor_text()
                .on_mouse_down("left", (_e, cx) => cx.stop_propagation())
                .child(Input.new(this.input).h_full().text_size(12).text_color(t.foreground)),
            ),
        ),
      );

    // A full-app window (mod.json): mod.json can't size it "window minus the bands".
    const panel = v_flex()
      .id("changes")
      .flex_1()
      .min_h(0)
      .rounded(10)
      .overflow_hidden()
      .bg(t.background)
      .border_1()
      .border_color(t.border)
      .text_color(t.foreground)
      .text_size(13)
      .track_focus(this.handle)
      .on_key_down((e, cx) => this.onKey(e, cx))
      // Presses inside the panel neither drag the window nor close it.
      .on_mouse_down("left", (_e, cx) => cx.stop_propagation())
      .child(header)
      .child(h_flex().flex_1().min_h(0).w_full().child(sidebar).child(diff))
      .when(Boolean(this.note), (e) =>
        e.child(
          div().px(12).py(4).border_t(1).border_color(t.border).text_size(11).text_color(t.muted).child(this.note),
        ),
      );
    return fit(panel);
  }
}
