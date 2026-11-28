import AppKit
import Carbon.HIToolbox

// A strip of a target window, anchored to its top or bottom edge, full window width.
struct Band {
    enum Edge { case top, bottom }
    let edge: Edge
    let offset: CGFloat  // pt from that edge
    let height: CGFloat
    var width: CGFloat? = nil // pt from the window's left edge; nil = full width
}

// What to hide in which app. Add more entries for other windows.
struct Mask {
    let app: String
    let color: NSColor
    let bands: [Band]
    // Terminal row grid (pt): bottom bands are measured from the last full row, not the window edge,
    // since the leftover strip below it changes with window height (16" vs 14" screen).
    var grid: Grid? = nil
}
// chrome: fixed pt around the rows (tab bar + paddings); bottom: fixed padding under the last row.
// Herdr centers the rows, so half of the leftover (< one row) also goes under the last row.
struct Grid { let chrome, row, bottom: CGFloat }

// Empty strip between the last full terminal row and the window's bottom edge.
func gridPad(_ g: Grid?, windowHeight h: CGFloat) -> CGFloat {
    g.map { $0.bottom + ((h - $0.chrome).truncatingRemainder(dividingBy: $0.row) / 2).rounded(.down) } ?? 0
}
// Measured from Herdr screenshots: 1085 = 16" MacBook, 950 = 14"; 940..925 = 14" window resized.
let herdrGrid = Grid(chrome: 55, row: 20, bottom: 9) // JetBrains Mono 15pt
for (h, pad) in [(1085, 14), (950, 16), (940, 11), (935, 9), (930, 16), (925, 14)] as [(CGFloat, CGFloat)] {
    assert(gridPad(herdrGrid, windowHeight: h) == pad, "gridPad(\(h))")
}


let masks = [
    Mask(app: "Herdr", color: NSColor(srgbRed: 0x30 / 255, green: 0x31 / 255, blue: 0x35 / 255, alpha: 1), bands: [
        Band(edge: .top, offset: 0, height: 38),      // title/tab bar
        // Bottom bands: pt above the last terminal row (rows are 20pt: footer, separator, prompt, separator, blank, status, spinner).
        Band(edge: .bottom, offset: 62, height: 57),  // Claude status row + the separator above the prompt (not the spinner line, it scrolls)
        Band(edge: .bottom, offset: 36, height: 26, width: 24), // the prompt's ❯ (typed text starts at 28pt)
        Band(edge: .bottom, offset: 0, height: 36),   // separator below the prompt + footer (mode line); grows down to the window edge
    ], grid: herdrGrid),
    Mask(app: "Zed", color: NSColor(srgbRed: 0x30 / 255, green: 0x31 / 255, blue: 0x35 / 255, alpha: 1), bands: [
        Band(edge: .top, offset: 0, height: 35),      // title bar
        Band(edge: .bottom, offset: 0, height: 28),   // status bar
    ]),
    Mask(app: "Google Chrome", color: NSColor(srgbRed: 0x30 / 255, green: 0x31 / 255, blue: 0x35 / 255, alpha: 1), bands: [
        Band(edge: .top, offset: 0, height: 47),      // toolbar (traffic lights, address bar, extensions) + its bottom border
    ]),
]

// Band rect in CG global coords (top-left origin), given the target window's CG bounds.
// macOS window corner radius (continuous curve), fitted pixel-by-pixel against Zed, Herdr and Chrome screenshots
let cornerRadius: CGFloat = 12
let sideMargin: CGFloat = 2 // pt left/right, keeps the target window border visible
let border: CGFloat = 1 // pt, the window's light edge line; the fill is inset by it so top/bottom edges and corners keep it too
func bandRect(_ b: Band, in w: CGRect, pad: CGFloat = 0) -> CGRect {
    // bottom bands sit pad higher; one touching the grid bottom also covers the pad strip below it
    let shift = b.edge == .top ? 0 : pad
    let lo = b.edge == .bottom && b.offset == 0 ? 0 : b.offset + shift
    let hi = b.offset + b.height + shift
    let y = b.edge == .top ? w.minY + lo : w.maxY - hi
    return CGRect(x: w.minX + sideMargin, y: y, width: (b.width ?? w.width - sideMargin) - sideMargin, height: hi - lo)
}
assert(bandRect(Band(edge: .bottom, offset: 0, height: 64), in: CGRect(x: 0, y: 32, width: 1512, height: 950)) == CGRect(x: 2, y: 918, width: 1508, height: 64))
assert(bandRect(Band(edge: .bottom, offset: 0, height: 36), in: CGRect(x: 0, y: 32, width: 1728, height: 1085), pad: 14) == CGRect(x: 2, y: 1067, width: 1724, height: 50))
assert(bandRect(Band(edge: .bottom, offset: 36, height: 26), in: CGRect(x: 0, y: 32, width: 1728, height: 1085), pad: 14) == CGRect(x: 2, y: 1041, width: 1724, height: 26))

// Frontmost on-screen normal window of an app: CG bounds + window number.
// Size check skips the app's small helper windows that are also layer 0 (Chrome's hover cards,
// omnibox dropdown, top-edge toolbar strip): picking one of those moved the mask off the real header.
func targetWindow(of app: String) -> (bounds: CGRect, id: Int)? {
    let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] ?? []
    for w in list where w[kCGWindowOwnerName as String] as? String == app && w[kCGWindowLayer as String] as? Int == 0 {
        if let d = w[kCGWindowBounds as String] as? NSDictionary, let r = CGRect(dictionaryRepresentation: d), r.width >= 400, r.height >= 300,
           let id = w[kCGWindowNumber as String] as? Int { return (r, id) }
    }
    return nil
}

// Panel is transparent; its fill is a window-sized rounded layer clipped to the band,
// so bands touching the window's top/bottom edge get the window's own corner rounding.
func makePanel(_ m: Mask) -> NSWindow {
    let p = NSWindow(contentRect: .zero, styleMask: .borderless, backing: .buffered, defer: false)
    p.backgroundColor = .clear
    p.isOpaque = false
    let v = p.contentView!
    v.wantsLayer = true
    v.layer!.masksToBounds = true
    let fill = CALayer()
    fill.backgroundColor = m.color.cgColor
    fill.cornerRadius = cornerRadius // not concentric (11): 12 leaves the border's soft inner fringe on the curve visible
    fill.cornerCurve = .continuous
    v.layer!.addSublayer(fill)
    p.ignoresMouseEvents = true
    p.hasShadow = false
    // Not .canJoinAllSpaces: a panel lives on the Space it was shown on and slides with it when you
    // switch Spaces, instead of being hidden and re-shown a tick late (the flicker).
    // .transient: Mission Control / App Exposé hide the panels instead of listing them as windows.
    p.collectionBehavior = [.transient, .fullScreenAuxiliary]
    return p
}

let app = NSApplication.shared
app.setActivationPolicy(.accessory)

var enabled = true
let panels = masks.map { m in m.bands.map { _ in makePanel(m) } }

func refresh() {
    let primaryH = NSScreen.screens[0].frame.height
    let front = NSWorkspace.shared.frontmostApplication?.localizedName
    for (m, ps) in zip(masks, panels) {
        guard enabled else { ps.forEach { $0.orderOut(nil) }; continue }
        // Window not on this Space (hidden, minimized, closed): hide only masks shown here; ones parked
        // on the window's own Space stay there, so they are already in place when you switch back.
        guard let (w, id) = targetWindow(of: m.app) else { ps.filter(\.isOnActiveSpace).forEach { $0.orderOut(nil) }; continue }
        for (b, p) in zip(m.bands, ps) {
            if !p.isOnActiveSpace { p.orderOut(nil) } // window moved to this Space: re-showing it below moves the mask here
            let r = bandRect(b, in: w, pad: gridPad(m.grid, windowHeight: w.height))
            p.setFrame(NSRect(x: r.minX, y: primaryH - r.maxY, width: r.width, height: r.height), display: false)
            CATransaction.begin(); CATransaction.setDisableActions(true)
            // window rect in panel-local y-up coords
            p.contentView!.layer!.sublayers![0].frame = CGRect(x: w.minX - r.minX, y: r.maxY - w.maxY, width: w.width, height: w.height).insetBy(dx: border, dy: border)
            CATransaction.commit()
            // Frontmost app: floating level, so raising its window on activation can't cover the masks (no flash).
            // Cost: its own popups/dialogs over the strips are hidden too. Background apps: normal level, just above their window.
            if m.app == front { p.level = .floating; p.orderFront(nil) } else { p.level = .normal; p.order(.above, relativeTo: id) }
        }
    }
}

// shortcut: polls window bounds 10x/s; switch to AX move/resize observers if CPU matters.
Timer.scheduledTimer(withTimeInterval: 0.1, repeats: true) { _ in refresh() }
// Swap levels the moment the frontmost app changes instead of waiting for the next tick.
NSWorkspace.shared.notificationCenter.addObserver(forName: NSWorkspace.didActivateApplicationNotification, object: nil, queue: .main) { _ in refresh() }

// Global hotkey Cmd+` toggles masking (Carbon hotkeys need no Accessibility permission).
var hotKeyRef: EventHotKeyRef?
var spec = EventTypeSpec(eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyPressed))
InstallEventHandler(GetApplicationEventTarget(), { _, _, _ in
    enabled.toggle()
    refresh()
    return noErr
}, 1, &spec, nil, nil)
RegisterEventHotKey(UInt32(kVK_ANSI_Grave), UInt32(cmdKey), EventHotKeyID(signature: OSType(0x4F564C59), id: 1),
                    GetApplicationEventTarget(), 0, &hotKeyRef)

refresh()
app.run()
