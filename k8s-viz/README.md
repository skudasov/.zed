# k8s-viz

A simple record and replay tool to visualize services logs to events and draw them in UI.

Works for any service running in Docker or K8s.

## Live: local Docker agents (default)

This will start the tool to monitor local `noop-agents` and `dev` control plane.

```sh
cargo run -- rules/fleet-real.yml --preset noop-agents
```

## Live: Kubernetes agents

This will start the tool to monitor local `kind` agents and `dev` control plane.

```sh
cargo run -- rules/fleet-real.yml --preset k8s-agents
```

## Replay a recording

Every live run writes raw lines to `recordings/<name>-<unix secs>.tsv`. Replay one with:

```sh
cargo run -- recordings/multi-1796039161.tsv rules/fleet-real.yml
```

The recording's last line is anchored to "now", so play/pause, scrubbing and zoom work like a live
run. Replay opens paused on the first recorded line; press `space` (or `play`) to run it forward.
Replay does not write another recording. The box layout and group rectangles still come from
`rules/fleet-real.layout.json` and `rules/fleet-real.groups.json`; edit the rules file and run the
same command to try new rules against old logs.

## Single context or namespace

```sh
cargo run -- <namespace> rules/fleet-real.yml
cargo run -- 'k8s:<context>/<namespace>[:<container>][=<box>]' rules/fleet-real.yml
cargo run -- 'docker:<container>[=<box>]' rules/fleet-real.yml
```

The first form watches the current kube context; the others watch one explicit source. Controls and
the recording format are in `design.md`.
