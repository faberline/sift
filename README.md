# Sift

## Brief

Sift is one SRE product for logs, metrics, and traces.

Users see one Rust binary, API, CLI, MCP server, container image, version, and
Kubernetes resource. A small installation can run the `all` role. A larger GKE
installation can run the same binary as `agent`, `gateway`, `query`, `store`,
`control`, or `operator` roles.

Sift is Agent First. It has no Web UI. Agents use read-only MCP tools.
Operators manage error groups, alert rules, and saved queries through the
same API and CLI. The old generic event, profile, audit, and evaluation APIs
remain removed.

Sift owns its storage engines. It does not require Loki, Mimir, Tempo,
ClickHouse, or another external database. GCS is an optional long-term segment
and backup store for GKE.

The product direction follows these useful parts of mature products:

| Product | Sift direction |
|---|---|
| [Datadog](https://docs.datadoghq.com/getting_started/tagging/unified_service_tagging/) | Use one service, environment, and version identity across every signal. |
| [Grafana Cloud](https://grafana.com/docs/grafana-cloud/) | Give users one product while each signal keeps a suitable internal engine. |
| [New Relic](https://docs.newrelic.com/docs/nrql/get-started/introduction-nrql-new-relics-query-language/) | Give users one versioned query entry point. |
| [Elastic Observability](https://www.elastic.co/docs/solutions/observability) | Separate hot data, archived data, retention, alerts, and SLO work. |
| [Honeycomb](https://docs.honeycomb.io/investigate/query/build/) | Make trace-led diagnosis and high-cardinality evidence easy to retrieve. |

## Primary workflow

1. Start Sift with a writable data volume at `/var/lib/sift`.
2. Send OTLP logs, metrics, and traces to the Sift gateway.
3. Send Prometheus Remote Write 1.0 metrics when a Prometheus client is used.
4. Query one signal or correlate several signals through the Sift API, CLI, or MCP tools.
5. Keep recent data on the Sift volume and commit immutable Parquet segments to GCS when GCS is configured.

## Signal ingest

Sift accepts the official OpenTelemetry Protocol, called OTLP.

| Transport | Endpoint | Contract |
|---|---|---|
| OTLP/HTTP | `POST /v1/logs` | JSON, Protobuf, gzip, and partial success |
| OTLP/HTTP | `POST /v1/metrics` | JSON, Protobuf, gzip, and partial success |
| OTLP/HTTP | `POST /v1/traces` | JSON, Protobuf, gzip, and partial success |
| OTLP/gRPC | port `4317` | Official generated logs, metrics, and traces services with gzip |
| Prometheus | `POST /prometheus/api/v1/write` | Stable Remote Write 1.0 with Snappy block compression |

Remote Write 2.0 is experimental and is rejected. The removed `/v1/events`
and `/v1/events:write` routes return `404`.
Durable append failures return retryable errors. An OTLP partial-success
response describes invalid input items. It does not acknowledge a failed write.

The external Remote Write gate pins Prometheus compliance commit
`67b8327a2e93dc28f64d4b21bbce00b362f565d5` and a digest-pinned Go image. It
runs only the official RW1 receiver compatibility cases because the remaining
upstream receiver suite targets RW2. The Rust `prometheus_api` E2E also requires
a successful durable write and query readback because the upstream suite does
not check stored data.

Prometheus queries reject selectors above 1,000 candidate series. Range
queries also reject more than 11,000 evaluation steps or more than 1,000,000
series-step evaluations. The metric projection checks candidate cardinality
before it loads points. It skips disk chunks outside the requested time window
and rejects a query before it scans more than 250,000 source points or
materializes more than 64 MiB of source metric data.

The gateway checks request size, schema, project scope, quotas, and sensitive
fields before it forwards an accepted batch to the store role. The store only
acknowledges a replicated write after the Raft quorum has made it durable.

## Query and agent surface

The main product API is:

| Method | Path | Purpose |
|---|---|---|
| `POST` | `/api/v1/query` | Run a versioned logs, metrics, or traces query. |
| `POST` | `/api/v2/query` | Run a bounded metric expression or exact log count. |
| `GET` | `/api/v1/alert-rules` | Read alert rules. |
| `PUT`, `DELETE` | `/api/v1/alert-rules/{id}` | Change an alert rule. |
| `GET` | `/api/v1/alerts` | Read alert state. |
| `PUT` | `/api/v1/alerts/{id}/mute` | Set or clear a mute. |
| `GET` | `/api/v1/error-groups` | Read error groups. |
| `PUT` | `/api/v1/error-groups/{id}` | Set the error status. |
| `GET` | `/api/v1/saved-queries` | Read saved queries. |
| `PUT`, `DELETE` | `/api/v1/saved-queries/{id}` | Change a saved query. |
| `POST` | `/api/v1/logs/tail` | Wait for new matching logs for a bounded time. |
| `GET` | `/api/v1/traces/{trace_id}` | Read one trace with explicit gap diagnostics. |
| `POST` | `/api/v1/correlate` | Find related signals by trace, span, service, exemplar, or time. |
| `GET` | `/api/v1/services` | List known services and their environments and versions. |
| `GET` | `/api/v1/queries/{query_id}` | Read a persisted asynchronous query job. |
| `GET` | `/prometheus/api/v1/query` | Run an instant PromQL query. |
| `GET` | `/prometheus/api/v1/query_range` | Run a range PromQL query. |

`QueryRequestV1` is a versioned JSON abstract syntax tree. An abstract syntax
tree is a structured query, not a free-form query string. It supports project,
environment, time range, signal type, Boolean filters, equality, membership,
existence, ranges, text, regular expressions, limits, cursors, and sync or
async execution. Metric queries add a function, step, and group fields. Trace
queries add service, operation, duration, status, and attribute fields.

Responses include `data`, `next_cursor`, `watermark`, `partial`, `warnings`,
`stats`, and an optional `query_id`. Expensive async jobs are saved under
`query-jobs` and survive a process restart.

The MCP endpoint is `/mcp`. The same Rust binary also supports:

```sh
sift mcp serve --stdio --endpoint http://127.0.0.1:7380
```

The MCP endpoint exposes these read-only tools:

- `sift_query`
- `sift_get_trace`
- `sift_correlate`
- `sift_list_services`
- `sift_tail_logs`
- `sift_list_alert_rules`
- `sift_list_alerts`
- `sift_list_error_groups`
- `sift_list_saved_queries`

The CLI and MCP clients call the same Sift API and use the same JSON schemas.

## Durable storage

Every normal Sift mode is durable by default. The data directory order is:

1. `--data-dir`
2. `SIFT_DATA_DIR`
3. `/var/lib/sift`

Sift does not fall back to the current directory or `/tmp`. It refuses to start
when the data root is not writable. `--ephemeral` creates a temporary root only
for the local `all` role. Production roles and production environments reject
that flag.

The fixed layout is:

```text
/var/lib/sift/
├── layout.json
├── control/
├── wal/
│   ├── logs/
│   ├── metrics/
│   └── traces/
├── segments/
│   ├── logs/
│   ├── metrics/
│   └── traces/
├── indexes/
├── snapshots/
├── archive-cache/
├── gateway-spool/
├── query-jobs/
├── agent/
└── tmp/
```

`layout.json` stores the format version, cluster ID, node ID, and role. A
process lock prevents two processes from opening one root. Directories use
mode `0700`. Data files use mode `0600`. Temporary files stay on the same file
system so Sift can use an atomic rename.

Sift checks the WAL, segment manifest, segments, and indexes when it starts.
It can rebuild an index from committed segments. It cannot replace a missing
WAL or committed segment with an index. A Sift 0.1.1 legacy root is refused and
is not changed. This version has no automatic legacy migration.

Each signal has its own WAL and immutable segment tree. A Raft batch is bounded
by 10 milliseconds or 1 MiB. Three-voter roles require two durable voters for
an acknowledgement. A committed GCS archive writes Snappy-compressed Apache
Parquet objects first. It then writes content-addressed 64 KiB catalog pages
and a fixed-size V10 root manifest last. Cleanup uses a paged plan and a durable
cursor. A restart resumes at the next object. Only the committed root permits
WAL compaction. A failed archive keeps the WAL. Local capacity limits return
retryable backpressure before the volume is exhausted.

Retention scans at most 64 archive segments per generation. The manifest keeps
the next catalog key and one fixed cutoff. A caught-up voter applies the small
source/target delta. Only an empty, behind, or inconsistent voter downloads the
full archive.

Sift guarantees exact event-ID idempotency for six hours after its stored
`acknowledged_at` time. The leader selects this Raft decision time before the
proposal. Every voter stores the same value. `AppendResult` returns this value.
A network response can arrive later and does not change the stored decision
time. A retry in the six-hour period returns the original cursor and timestamp
across a process restart or voter failover. Sift makes no duplicate-suppression
promise after six hours. This limit does not change telemetry retention.
Telemetry stays queryable for up to 180 days under the fixed hot and archive
policy.

The in-memory trace view keeps the latest 100,000 spans by default. It evicts
the oldest spans and their lookup entries as it fills. It applies the same cap
when restoring a snapshot. The durable journal has its own retention policy.

## Quickstart

Pick one path. Each command below exists in this repository.

### Local binary

```sh
sh ./install.sh
sift serve --role all --data-dir ./sift-data
```

Check it with `curl -fsS http://127.0.0.1:7380/readyz`. `install.sh` installs
the newest `sift@X.Y.Z` GitHub release into `~/.local/bin`. Pin one with
`SIFT_VERSION=sift@X.Y.Z`. The script stops when the `.sha256` file is missing;
`SIFT_INSTALL_SKIP_VERIFY=1` installs without the check. No release is published yet, so until then build
with `cargo build --locked --release -p sift` and run
`target/release/sift serve --role all --data-dir ./sift-data`.

### Docker

```sh
docker compose -f compose.yaml up --build
```

In another shell, check it with `curl -fsS http://127.0.0.1:7380/readyz`.
The `sift-data` named volume keeps the data (see [Dockerfile](Dockerfile) and
[compose.yaml](compose.yaml)).

### GKE

1. Copy [k8s/overlays/template](k8s/overlays/template) to a new directory
   under `k8s/overlays/` and replace each `REPLACE_ME__` value in its
   `sift.yaml`.
2. Create the peer TLS Secret named in `spec.peerTlsSecret`, as described in
   [docs/operations/ha.md](docs/operations/ha.md).
3. Apply the parts in this order. Steps 1 and 2 need the privileged identity
   (cluster-scoped objects). Steps 3 and 4 need the namespaced identity.
   The CRD is in [k8s/crd](k8s/crd); the operator parts are in [k8s/operator](k8s/operator).

   ```sh
   # 1. Privileged identity: CRD, ClusterRole, ClusterRoleBinding.
   kubectl apply -k k8s/operator/cluster
   # 2. Privileged identity, optional: the sift-system Namespace. Skip it when the Namespace exists.
   kubectl apply -k k8s/operator/namespace
   # 3. Namespaced identity: ServiceAccount and operator Deployment.
   kubectl apply -k k8s/operator/namespaced
   # 4. Namespaced identity: the Sift object (your copy of k8s/overlays/template).
   kubectl apply -k k8s/overlays/<your-copy>
   ```

   Step 4 must come after step 1, because the `Sift` kind needs the CRD.
   One command still installs all operator parts: `kubectl apply -k k8s/base`.
   An instance overlay no longer installs the operator.
4. Run `kubectl -n <namespace> get sift`.

### Releases

Release tags look like `sift@X.Y.Z`. Find the newest one on the
[releases page](https://github.com/faberline/sift/releases), or run
`gh release list --repo faberline/sift`. No release exists until the first
one is published.

Next: [docs/operations/ha.md](docs/operations/ha.md) for high availability and
[docs/pilot.md](docs/pilot.md) for a small trial.

## Deployment model

The one Sift binary supports these roles:

| Role | Work |
|---|---|
| `all` | Run a persistent single-process product for local use, Docker, and small installations. On Kubernetes, `spec.topology: singleNode` runs it as one Pod on one PVC; see [Single-node operations](docs/operations/single-node.md). |
| `agent` | Collect local files, standard input, or Kubernetes CRI logs and keep checkpoints. |
| `gateway` | Authenticate and forward HTTP and OTLP/gRPC ingest, query, and MCP traffic. |
| `query` | Serve query traffic from the durable store source of truth. |
| `store` | Own the logs, metrics, and traces WAL, segments, projections, and Raft group. |
| `control` | Own durable cluster control state in its own Raft group. |
| `operator` | Reconcile the Sift Kubernetes resource. |

The checked-in Docker image sets `SIFT_DATA_DIR=/var/lib/sift`, declares that
path as a volume, and runs Sift as a non-root user. The example uses a named
volume:

```sh
docker compose -f compose.yaml up --build
```

Removing the container does not remove the `sift-data` volume.

The Kubernetes operator creates gateway and query Deployments, store and
control StatefulSets, log and metric agent DaemonSets, Services, PVCs, disruption budgets,
and a NetworkPolicy. Each stateful or local-state role mounts a PVC at
`/var/lib/sift`. The agent keeps its checkpoint under `/var/lib/sift/agent`.
The gateway and query roles keep their spool and job state under the same root.

The store and control roles use one fixed three-voter topology. Their dedicated
Raft listener is port `7381` and requires mutual TLS. The Secret named by
`spec.peerTlsSecret` must contain `tls.crt`, `tls.key`, and `ca.crt`. Its server
certificate must cover the pod DNS names below the store and control headless
Services. A `singleNode` instance has no store or control roles and no Raft group; see [Single-node operations](docs/operations/single-node.md).

Kubernetes delegated authentication has two cluster prerequisites. The Sift
operator creates one per-instance `system:auth-delegator` ClusterRoleBinding.
Its own ClusterRole allows ClusterRoleBinding apply and `bind` on only that
built-in role. A finalizer removes the binding when auth is disabled or the
Sift resource is deleted. The operator also discovers the ready
`default/kubernetes` endpoint and limits review calls to that exact IP. Sift
fails closed when either step fails.

Dataplane V2 with
[FQDN Network Policy](https://docs.cloud.google.com/kubernetes-engine/docs/how-to/fqdn-network-policies)
is required only when a `gs://` archive, bootstrap manifest or backup
destination, or `alerting.allowedHosts`, is configured. Without them the
operator renders no `FQDNNetworkPolicy`, does not look for FQDN support, and
installs on a cluster without it. The operator still checks for old
`google-apis` policies when it prunes, so on a cluster that does not serve
`networking.gke.io/v1alpha1` the instance reports the condition `PruneBlocked`
with reason `ApiNotServed`; every other object is still applied. When a
destination or host list is configured and the cluster does not serve
`FQDNNetworkPolicy`, reconcile fails with "FQDN Network Policy is required but
not served". Sift uses the policies to let the store, control and backup roles
reach only `storage.googleapis.com` on port 443; the control role also gets a
`webhooks` policy for `alerting.allowedHosts`. Each policy selects one Sift
instance and one role. Removing a `gs://` destination removes its policy.
Standard NetworkPolicy rules allow only the discovered Kubernetes API endpoint,
the GKE metadata server, cluster DNS, and the named Sift role peers.
The optional field `spec.retentionDays` sets how many days of events Sift keeps. The default is 180 and the maximum is 180; the Sift resource is refused with a value of 0 or above 180. A shorter value lowers PVC and GCS use. The operator passes it as `--retention-days` to the store, control and all-role workloads.

## Security

Static token mode reads a role registry from a mounted Secret. Kubernetes mode
checks each bearer token with TokenReview. It then checks the requested project
and operation with SubjectAccessReview. Cross-project access is rejected.

The agent and backup jobs use an audience-bound projected ServiceAccount token.
They read the token file for every request so token rotation does not require a
restart. Peer traffic uses mutual TLS on a port that is separate from the
public API. The `/mcp` transport checks allowed Host and Origin values.

The gateway applies project scope and redaction before durable storage. Sift
does not print bearer tokens or private key material in normal errors.

## Current limits

The limits of Sift are in one place: [docs/operations/limits.md](docs/operations/limits.md). It lists each limit with the file where the code enforces it, and the known limits of this release.

Do not use a green unit or local integration test as evidence for a live GKE or
production performance claim.

## Contract discovery

The `sift` source owns the product boundary, Rust binary, signal engines,
public schemas, deployment files, and end-to-end tests.

An `apps/<name>` source is another Axiom application with its own product
boundary. A `core/<name>` source is a shared Rust contract from
[faberline/core](https://github.com/faberline/core) that Sift composes.
An `external:<name>` source is a protocol or file format maintained outside
this repository. Sift owns the adapter and compatibility tests for every
external contract that it adopts.

The runtime OpenAPI document is available at `/openapi.json`. Each test listed
below is an explicit Cargo test target under `tests`.

## Capabilities

### Capability index

| Capability | ID | User promise | Sources |
|---|---|---|---|
| Signal ingest | `signal-ingest` | Send logs, metrics, and traces through standard telemetry protocols. | `sift`<br>`external:opentelemetry`<br>`external:prometheus` |
| Unified investigation | `unified-investigation` | Query and correlate every phase-one signal through one product API. | `sift`<br>`core/index-text` |
| Durable local data | `durable-local-data` | Keep accepted data in one private and versioned persistent root. | `sift`<br>`core/storage-durable` |
| Replicated availability | `replicated-availability` | Keep acknowledged data after one voter fails. | `sift`<br>`core/raft-runtime`<br>`core/peer-tls` |
| Archive and restore | `archive-and-restore` | Commit immutable Parquet archives and restore their exact events. | `sift`<br>`core/storage-segment`<br>`core/service-projection`<br>`core/service-backup`<br>`external:apache-parquet` |
| Agent and CLI access | `agent-and-cli-access` | Let people and agents use the same read-only product schemas. | `sift`<br>`core/cli-std`<br>`external:model-context-protocol` |
| Kubernetes operation | `kubernetes-operation` | Run one Sift product as secure role-based GKE workloads. | `sift`<br>`core/service-k8s`<br>`core/service-auth` |
| Structured log collection | `structured-log-collection` | Resume file and CRI collection without silently skipping bytes. | `sift`<br>`core/service-observability` |

### Signal ingest

- ID: `signal-ingest`
- Promise: Accept official OTLP logs, metrics, and traces plus stable Prometheus Remote Write 1.0.
- Sources:
  - `sift` owns validation, limits, partial success, routing, and durable admission.
  - `external:opentelemetry` defines the official OTLP messages and collector services.
  - `external:prometheus` defines the stable Remote Write 1.0 wire contract.
- Gate: `bash ./test.sh --test it -- otlp_gcp_ingest::`
- Gate: `bash ./test.sh --test it -- otlp_grpc::`
- Gate: `bash ./test.sh --test it -- prometheus_api::`
- Gate: `bash tests/prometheus_compliance.sh`

### Unified investigation

- ID: `unified-investigation`
- Promise: Give logs, metrics, and traces one versioned query, correlation, service, and async-job surface.
- Sources:
  - `sift` owns the public query AST, correlation rules, projections, and response contract.
  - `core/index-text` supplies the embedded and rebuildable log index primitives.
- Gate: `bash ./test.sh --test it -- text_index_migration::`
- Gate: `bash ./test.sh --test it -- phase_one_api::`
- Gate: `bash ./test.sh --test it -- trace_store::`

### Durable local data

- ID: `durable-local-data`
- Promise: Refuse unsafe roots and recover accepted signal data from private WAL and segments.
- Sources:
  - `sift` owns the fixed layout, signal WAL, segments, lock, and startup checks.
  - `core/storage-durable` supplies framed durable logs and torn-tail recovery behavior.
- Gate: `bash ./test.sh --test it -- persistent_data_dir::`
- Gate: `bash ./test.sh --test it -- durable_signal_wal::`
- Gate: `bash ./test.sh --test it -- local_backpressure::`
- Gate: `bash ./test.sh --test it -- bounded_dedupe_window::`

### Replicated availability

- ID: `replicated-availability`
- Promise: Acknowledge replicated batches through a three-voter quorum and keep them after leader loss.
- Sources:
  - `sift` maps Sift batches into the shared Raft state machine and role topology.
  - `core/raft-runtime` supplies durable host, transport, apply, and snapshot behavior.
  - `core/peer-tls` supplies required mutual TLS for dedicated peer traffic.
- Gate: `bash ./test.sh --test it -- raft_batch::`
- Gate: `bash ./test.sh --test it -- raft_failover::`
- Gate: `bash ./test.sh --test it -- bounded_raft_state::`
- Gate: `bash ./test.sh --test raft_archive_checkpoint`

### Archive and restore

- ID: `archive-and-restore`
- Promise: Write immutable signal segments before the manifest, preserve WAL on archive failure, and make every voter adopt the same retained prefix before Raft compaction.
- Sources:
  - `sift` owns archive manifests, segment hashes, commit order, WAL compaction, and restore checks.
  - `core/storage-segment` supplies immutable paged catalogs and bounded catalog readers.
  - `core/service-projection` rebuilds typed projections when the retained source generation changes.
  - `core/service-backup` supplies destination, upload, fetch, and retention behavior.
  - `external:apache-parquet` defines the immutable columnar segment file format.
- Gate: `bash ./test.sh --test gcs_archive`
- Gate: `bash ./test.sh --test cold_query_archive`
- Gate: `bash ./test.sh --test retention_lifecycle`
- Gate: `bash ./test.sh --test paged_archive_gc`
- Gate: `bash ./test.sh --test raft_archive_checkpoint`
- Gate: `bash ./test.sh --test it -- live_backup::`

### Agent and CLI access

- ID: `agent-and-cli-access`
- Promise: Expose the same phase-one contracts through HTTP, CLI, and read-only MCP tools.
- Sources:
  - `sift` owns the CLI commands, OpenAPI schema, MCP tools, and client calls.
  - `core/cli-std` supplies common terminal output and operational command behavior.
  - `external:model-context-protocol` defines the MCP transports and tool exchange contract.
- Gate: `bash ./test.sh --test it -- cli_contract::`
- Gate: `bash ./test.sh --test it -- mcp_surface::`

### Kubernetes operation

- ID: `kubernetes-operation`
- Promise: Render durable role workloads with project authorization, peer TLS, and PVC recovery boundaries.
- Sources:
  - `sift` owns the Sift resource, operator adapter, role images, and network policy.
  - `core/service-k8s` supplies the shared reconcile and workload rendering framework.
  - `core/service-auth` supplies TokenReview, SubjectAccessReview, projected tokens, and fail-closed decisions.
- Gate: `bash ./test.sh --test it -- deployment_cli::`
- Gate: `bash ./test.sh --test it -- persistent_deployment::`
- Gate: `bash ./test.sh --test it -- kubernetes_auth::`

### Structured log collection

- ID: `structured-log-collection`
- Promise: Collect JSONL and CRI logs with durable checkpoints, bounded retry, quarantine, and byte-loss evidence.
- Sources:
  - `sift` owns source discovery, framing, retry, checkpoints, quarantine, and ingest mapping.
  - `core/service-observability` defines the structured service-log schema used by Axiom applications.
- Gate: `bash ./test.sh --test it -- collector_cri::`
- Gate: `bash ./test.sh --test it -- structured_stdout_collector_e2e::`

## Supporting documents

- [Roadmap](ROADMAP.md) defines the 0.3.0 single-node release and the 0.2.0 production delivery phases.
- [Status](STATUS.md) records current evidence and pending gates.
- [Production contract](docs/production-v1.md) defines load, recovery, and cutover gates.
- [High availability operations](docs/operations/ha.md) explains role deployment, peer TLS, backup, and recovery limits.
- [Structured stdout observability](docs/operations/structured-stdout.md) explains application and collector ownership.
- [Agent context](llms.txt) lists the supported build, test, and safety commands.
