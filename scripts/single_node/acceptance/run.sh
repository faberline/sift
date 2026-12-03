#!/usr/bin/env bash
# Setup phase of the single-node acceptance run. The aw reusable workflow
# calls this script with NAMESPACE, IMAGE, EVIDENCE_DIR, RUN_LABEL and
# KUBECONFIG set; the sift workflow also sets COST_CAP_USD (the cap that its
# guard job checked). The first argument (or PHASES) is an optional comma list
# that selects the phases; empty means all. It writes setup.json and
# cost-guard.json; the aw workflow tears everything down.
set -euo pipefail

: "${NAMESPACE:?}" "${EVIDENCE_DIR:?}" "${IMAGE:?}" "${COST_CAP_USD:?}"
start="$(date -u +%FT%TZ)"
mkdir -p "$EVIDENCE_DIR"

# 0. The phases to run: the first argument, else PHASES, else all. An unknown
#    name stops the script here, before any cluster call.
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PHASES="${1:-${PHASES:-}}"
selected="$(python3 -B "$here/phases.py" select --phases "$PHASES")"
python3 -B "$here/phases.py" acceptance --phases "$PHASES" --evidence-dir "$EVIDENCE_DIR"

# 1. The Sift CR sets spec.imagePullSecrets, so the operator puts the pull
#    secret into every pod template. Delete the pods that the operator made
#    before that, so that they start again with the secret.
kubectl -n "$NAMESPACE" delete pod sift-all-0 --ignore-not-found
kubectl -n "$NAMESPACE" delete pod -l app.kubernetes.io/instance=sift,app.kubernetes.io/managed-by=sift-operator --ignore-not-found

# 2. Wait for the Pod to be Ready. Fail fast when the store PVC does not bind.
deadline=$((SECONDS + 900))
last_event=""
while true; do
  ready="$(kubectl -n "$NAMESPACE" get pod sift-all-0 \
    -o jsonpath='{.status.conditions[?(@.type=="Ready")].status}' 2>/dev/null || true)"
  if [[ "$ready" == "True" ]]; then
    break
  fi
  events="$(kubectl -n "$NAMESPACE" get events \
    --field-selector involvedObject.name=data-sift-all-0,reason=ProvisioningFailed \
    -o jsonpath='{range .items[*]}{.message}{"\n"}{end}' 2>/dev/null || true)"
  if [[ -n "$events" ]]; then
    last_event="$(printf '%s\n' "$events" | tail -n 1)"
    if final="$(printf '%s\n' "$events" | python3 -B "$here/phases.py" provisioning-final)"; then
      kubectl -n "$NAMESPACE" describe pvc data-sift-all-0 || true
      echo "the store PVC data-sift-all-0 (242Gi, class dynamic-rwo) did not bind: $final. Do not ask for a quota; report blocked with this figure." >&2
      exit 1
    fi
  fi
  if ((SECONDS >= deadline)); then
    kubectl -n "$NAMESPACE" describe pod sift-all-0 || true
    [[ -z "$last_event" ]] || echo "last event (ProvisioningFailed): $last_event" >&2
    echo "Pod sift-all-0 was not Ready in 900 s" >&2
    exit 1
  fi
  sleep 10
done

# 3. Write the setup result.
end="$(date -u +%FT%TZ)"
nodes="$(kubectl get nodes -l faberline.dev/pool=sift-server --no-headers | wc -l)"
jq -n --arg start "$start" --arg end "$end" --argjson nodes "$nodes" --arg image "$IMAGE" \
  '{phase: "setup", node_count: $nodes, start: $start, end: $end, image: $image, pod: "sift-all-0", pvc: "data-sift-all-0"}' \
  > "$EVIDENCE_DIR/setup.json"

# 4. The phases, in order. Stop at the first failure so that no paid time is
#    spent after it; the remaining phases get a fail result "not run".
inputs="$here/../../production/cost-inputs.single-node.json"
failed=""
for phase in $selected; do
  if [[ -n "$failed" ]]; then
    python3 -B "$here/phases.py" fail "$phase" --evidence-dir "$EVIDENCE_DIR" --reason "not run: phase $failed failed"
    continue
  fi
  if ! python3 -B "$here/phases.py" guard "$phase" --cost-inputs "$inputs" --phases "$PHASES" --cap-usd "$COST_CAP_USD" --elapsed-seconds "$SECONDS" --evidence-dir "$EVIDENCE_DIR"; then
    python3 -B "$here/phases.py" fail "$phase" --evidence-dir "$EVIDENCE_DIR" --reason "cost guard refused before phase $phase; see cost-guard.json"
    failed="$phase"
    continue
  fi
  limit="$(python3 -B "$here/phases.py" timeout "$phase" --cost-inputs "$inputs")"
  if ! timeout "$limit" python3 -B "$here/phases.py" run "$phase" --cost-inputs "$inputs" --evidence-dir "$EVIDENCE_DIR"; then
    [[ -f "$EVIDENCE_DIR/$phase.json" ]] || python3 -B "$here/phases.py" fail "$phase" --evidence-dir "$EVIDENCE_DIR" --reason "no result: timeout of $limit s or a crash"
    jq -r '"phase \(.phase): \(.result): \(.detail)"' "$EVIDENCE_DIR/$phase.json" >&2 || true
    failed="$phase"
  fi
done
[[ -z "$failed" ]]
