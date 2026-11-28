// f2: renames the focused tab in a window (Herdr's `prompt` mod), not the dialog plain
// tab.rename shows: a dialog dims the app, which the window-overlay masks don't match.
import { View, div } from "gpui-kit";
import { focused, spaces, props, closeOverlay, openOverlay } from "herdr";

export default class RenameTab extends View {
  init() {
    if (!props()) return; // `herdr-app check` loads the mod with no overlay: do nothing
    closeOverlay(props().overlay);
    const f = focused();
    const tab = spaces().find((s) => s.id === f?.space)?.tabs.find((t) => t.id === f.tab);
    if (!tab) return;
    // Same props Herdr gives `prompt`: Enter runs command with {name}, Esc closes. "" gives the tab its number again.
    openOverlay({ mod: "prompt", kind: "window", key: "ask-name", width: 360,
      props: { title: "Rename tab", value: tab.named ? tab.name : "", command: { name: "tab.rename", args: { id: tab.id } } } });
  }
  render() {
    return div();
  }
}
