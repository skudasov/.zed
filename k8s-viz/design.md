# k8s-viz — design

**Idea:** understand a running system by watching its logs, not its code. Each pod is a box,
each interaction is an arrow, and the log lines that matter become short labels that flash on
the box or arrow at the moment they happen. Pointing the tool at a new deployment should only
need a new rules file.

## Pipeline

```
log source ──lines──▶ rules ──Event──▶ State ──Scene──▶ renderer
(k8s pods,            (regex →          (apps, edges,    (gpui)
 later: files)         from/to/label)    fading labels)
```

- **Source**: live `kube` log streams, lines tagged with the pod's `app` label. Every run records the raw
  lines to `recordings/<ns>-<unix secs>.tsv` (`<unix ms>\t<app>\t<line>`).
- **Timeline**: the app keeps the whole session in memory in time order, so the picture at any moment can be
  redrawn. Bottom bar: play/stop, `live`, and a slider with a mark per event (red = error).
  Keys: j/k stop and step 1s back/forward, space play/stop, End = live. Colors and font follow Herdr's zed theme. A log pane shows the raw lines up to the cursor.
- **Rules** (`rules/<demo>.txt`): `app regex | line regex | target app or - | label | mode`; target and label may use `$1..`; mode is `arrow` or `dot-arrow` with a target, `text` or `bold-text` with `-`;
  lines containing `ERROR` render red. A match yields an
  `Event { from, to?, text }`. Arrows (edges) are discovered from events. They are not declared up front.
- **State**: the apps, edges and live labels it has seen, plus a layout. `State::scene()` produces flat
  drawing primitives (boxes, arrows, labels), so the renderer only paints and all logic stays testable without a window.
- **Renderer**: gpui (`src/main.rs`): one `canvas` that paints the `Scene` every frame.

## Demo
- `fleet`: GitOps rollout, SAP (approval round over 2 cells) then SSP (state sync + agent polling). One shared
  `sim.sh` keyed on wall-clock seconds keeps all pods on one timeline.

## Next ideas
- Sticky per-pod status (e.g. `workflow: SAP r12 in progress`) next to the fading labels.
- Flow-ordered layout instead of a circle in pod-list order.
- Watch pods instead of listing them once, so restarts and scale-ups show up.
- Open an old recording in the app.
- Correlate events by id (e.g. order #N) to trace one request across services.
- Rule options: colour/severity, counters on edges instead of labels.
