up:
	kind create cluster --name k8s-viz
	kubectl apply -f k8s/fleet.yaml
	kubectl -n fleet rollout status deploy --timeout=120s

run:
	cargo run -- fleet rules/fleet.yaml

down:
	kind delete cluster --name k8s-viz
