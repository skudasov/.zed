// Asks for a name right after a space (worktrees included) or tab is created (cmd-j / cmd-k):
// Herdr's own `prompt` mod, but opened as a window, not the dialog space.rename / tab.rename
// without a name would show: a dialog dims the app, which the window-overlay masks don't match.
// Lives in a 0px block of the zed layout, since a mod only runs while the layout shows it.
// What exists when a machine's spaces first show up is left alone.
import { View, div } from "gpui-kit";
import { spaces, openOverlay } from "herdr";

// Same props Herdr gives `prompt`: Enter runs command with {name}, Esc closes. "" keeps the automatic name.
const ask = (kind, id) =>
  openOverlay({ mod: "prompt", kind: "window", key: "ask-name", width: 360, props: { title: `Name this ${kind}`, command: { name: `${kind}.rename`, args: { id } } } });

export default class AskName extends View {
  init() {
    this.seen = new Set();
    this.machines = new Set();
  }

  render() {
    for (const s of spaces()) {
      const fresh = this.machines.has(s.machine);
      if (fresh && !this.seen.has(s.id)) ask("space", s.id);
      else if (fresh) for (const t of s.tabs) if (!this.seen.has(t.id)) ask("tab", t.id);
      this.seen.add(s.id);
      s.tabs.forEach((t) => this.seen.add(t.id));
    }
    spaces().forEach((s) => this.machines.add(s.machine));
    return div();
  }
}
