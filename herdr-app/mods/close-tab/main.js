// cmd-w: closes the focused tab. Closing a space's last tab closes the space, which Herdr
// asks about in a dialog; that dims the app, which the window-overlay masks don't match,
// so this asks in a window (Herdr's `confirm` mod) instead.
import { View, div } from "gpui-kit";
import { run, focused, spaces, props, closeOverlay, openOverlay } from "herdr";

export default class CloseTab extends View {
  init() {
    if (!props()) return; // `herdr-app check` loads the mod with no overlay: do nothing
    closeOverlay(props().overlay);
    const f = focused();
    const space = spaces().find((s) => s.id === f?.space);
    if (!space) return;
    if (space.tabs.length > 1) return run("tab.close", { id: f.tab });
    // Same props Herdr gives `confirm`: Enter / Confirm runs command, Esc closes.
    openOverlay({ mod: "confirm", kind: "window", key: "close-tab", width: 360, height: 150,
      props: { title: "Close space?", detail: `${space.name} and its terminals end.`, command: { name: "tab.close", args: { id: f.tab, confirmed: true } } } });
  }
  render() {
    return div();
  }
}
