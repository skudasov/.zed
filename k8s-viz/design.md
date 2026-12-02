# k8s-viz — design

**Idea:** understand a running system by watching its logs, not its code. Each pod is a box,
each interaction is an arrow, and the log lines that matter become short labels that flash on
the box or arrow at the moment they happen. Pointing the tool at a new deployment should only
need a new rules file.

## Pipeline

```
log sources ──lines──▶ rules ──Event──▶ State ──Scene──▶ renderer
(k8s + docker)         (regex →          (groups, apps,   (gpui)
                        from/to/label)    edges, labels)
```

- **Source**: the rules file has named `sources:` presets (`k8s-agents`, `noop-agents`, ...); `--preset`
  picks one, and `default:` names the one used when no flag is given (else the first alphabetically).
  A preset is a list of K8s contexts/namespaces
  (`k8s:<context>/<namespace>[:<container>][=<box>]`), local Docker containers
  (`docker:<container>[=<box>]`), `agents:<context-pattern>` (one `cell-1..N` per matching kube
  context), or `docker-agents:<container-prefix>` (one `cell-1..N` per matching agent container). A
  positional namespace replaces the preset for a single-context run. A K8s source with no explicit
  container watches only containers a rule selects. Every live run records the raw lines to
  `recordings/<name>-<unix secs>.tsv` (`<unix ms>\t<pod>\t<container>[@<box>]\t<line>`).
- **Replay**: `cargo run -- recordings/<file>.tsv rules/<demo>.yaml` loads a recording instead of live
  sources, shifted so its last line is now, and opens paused at the first line: scrub or play it as
  history, e.g. to try new rules without the cluster. Timeline marks are coalesced into columns so a
  long recording cannot stall the first frame.
- **Groups**: labelled transparent rectangles from `groups:` in the rules file (auto-created per
  source when missing). A group needs only `name:`; `rect:` may be omitted, `[]`, `[x, y]`, or
  `[x, y, w, h]` — the first three get a movable 420x300 area at the origin. Drag the body to move
  one, drag the bottom-right handle to resize it; both are saved, with box positions and the camera,
  in the rules file's managed settings block.
- **Timeline**: the app keeps the whole session in memory in time order, so the picture at any moment can be
  redrawn. Bottom bar: one ▶/■ play/stop button, its playback speed, and a slider with a mark per event
  (red = error).
  In live mode it stops/resumes event capture (resume jumps to now); in replay it plays/stops the
  timeline, and play at the end restarts from the first line.
  Keys: j/k step 50ms back/forward, J/K step 1s, space play/stop, End = live, Cmd+S slower,
  Cmd+Shift+S faster in 10% steps, +/- zoom,
  0 resets the camera. Scroll pans; Cmd/Ctrl-scroll zooms at the pointer. Pan/zoom are saved to the
  rules file's `view:` block and restored on the next run. `/` (or a click on the filter bar) edits a
  regex that hides non-matching log lines; the wheel over the log pane scrolls it. Colors and font
  follow Herdr's zed theme. A log pane shows the raw lines up to the cursor.
- **Rules** (`rules/<demo>.yml`, format in its header): a `sources:` list plus a `rules:` list of
  `{pod?, container?, line, to?, label, mode}` (a bare rule list still works). Pod and container select
  where a line comes from, `to` and `label` may use `$1..`; mode is `arrow` or `dot-arrow` with `to`,
  `text` or `bold-text` without. Containers the rules name outright get boxes from the start, and
  containers their `pod`/`container` selectors match are watched; everything else is ignored. Lines
  containing `ERROR` render red. A match yields an `Event { from, to?, text }`, and arrows (edges) appear
  once an event uses them. Labels may carry short identity tags: `<app>@<deploy-hash>` for the
  deployment, `wf <temporal-id>` for the workflow (child workers show the parent RunID),
  `spec <hash>` for the signed specification, `spec <hash> = <digest>` for the OCI bundle a cell
  built, and `dep-<id>` for the agent deployment. The raw log pane always has the full values.
  `event_ttl_ms` at the top of the file sets how long labels stay (default 1500 ms).
- **State**: the apps, edges, live labels, pinned boxes and groups it has seen. `State::scene()` produces flat
  drawing primitives (groups, boxes, arrows, labels), so the renderer only paints and all logic stays testable without a window.
- **Renderer**: gpui (`src/main.rs`): one `canvas` that paints the `Scene` every frame.

## Next ideas
- Sticky per-pod status (e.g. `workflow: SAP r12 in progress`) next to the fading labels.
- Flow-ordered layout instead of a circle in pod-list order.
- Watch pods instead of listing them once, so restarts and scale-ups show up.
- Open an old recording in the app.
- Correlate events by id (e.g. order #N) to trace one request across services.
- A persistent per-deployment inspector (pipeline, workflow/run ids, approval ids, spec hashes,
  bundle digests, cells) instead of only the fading labels; the approval UUID is the missing link
  in today's logs (the agent logs it, the control plane does not).
- Rule options: colour/severity, counters on edges instead of labels.
