# Metric workload

`metric_workload.sh` starts a local `sift`, writes a fixed metric workload by
Prometheus Remote Write, runs a fixed query set, and prints one JSON line of
measured evidence.

Budgets are set by a person after reading measured numbers; this script has none.

## Run

```sh
WORKLOAD_REQUESTS=5 WORKLOAD_ITEMS=100 WORKLOAD_QUERIES=6 bash tests/perf/metric_workload.sh
```

Settings, all from the environment:

| Variable | Default | Meaning |
|---|---|---|
| `SIFT_BIN` | `<target>/debug/sift` | sift binary; built with cargo when missing |
| `WORKLOAD_REQUESTS` | 50 | remote write requests |
| `WORKLOAD_ITEMS` | 1000 | samples per request, 1 to 1000 |
| `WORKLOAD_QUERIES` | 20 | range queries, cycling over three fixed PromQL strings |
| `WORKLOAD_PROJECT` | perf | project written and queried |
| `WORKLOAD_OUT` | unset | optional file that also receives the JSON line |

Exit codes: 0 for a run with work; 1 for a failed write or query, a server
that does not start, or zero work; 2 for a bad setting or a host without Linux `/proc`.

Linux only: the script reads `/proc` for memory and CPU.

## JSON fields

One line on stdout, keys in this order:

- `samples_written`: requests times items per request.
- `queried_samples`: data points in the query responses.
- `samples_per_second`: samples written divided by the write phase time.
- `query_p50_ms`, `query_p95_ms`, `query_p99_ms`: query latency, nearest-rank method.
- `peak_rss_kib`: `VmHWM` of the sift process.
- `cpu_seconds`: user plus system CPU time of the sift process.
- `requests`, `items_per_request`, `queries`: the settings used.

All progress output goes to stderr.

## Regression check

`check_regression.py` compares one result with a stored baseline:

    python3 check_regression.py <result file> <baseline file> <threshold percent> [<upper threshold percent>] [--ignore <key>[,<key>...]]

The baseline is `baseline/metric.json`. It holds the six measured keys:
`samples_per_second`, `query_p50_ms`, `query_p95_ms`, `query_p99_ms`,
`peak_rss_kib` and `cpu_seconds`.

- Throughput (`samples_per_second`) regresses when it is below
  `baseline * (1 - threshold / 100)`. `<threshold percent>` applies to it.
- Latency, memory and CPU keys regress when they are above
  `baseline * (1 + upper / 100)`. `<upper threshold percent>` applies to them.
  Without the optional fourth argument, `<threshold percent>` applies to them too.
  A value at the limit passes.
- `--ignore <key>[,<key>...]` reads and validates the named keys but does not compare them. CI uses it for `query_p99_ms` of the log workload.

The metric baseline is the median of 18 CI runs on a fast or slow
`ubuntu-24.04` runner. CI uses `60` and `160` for the metric check.
CI runs the metric workload 3 times, takes the median of each compared key with `median_result.py`, and checks that median with the same thresholds. One slow query in one run does not fail the check; a slowdown in all runs does.
The log baseline is the median of 18 CI runs; CI uses `60` and `150` and ignores `query_p99_ms` for the log check, because that key varies from 78 to 272 ms between runs.

Exit codes: 0 pass (prints `perf ok`), 1 regression (one line per key on
stderr), 2 bad input (missing key, unreadable file, bad threshold).

Unit tests: `cd tests/perf && python3 -B -m unittest test_check_regression -v`.

# Log workload

`log_workload.sh` starts a local `sift`, writes a fixed log workload as OTLP
logs (protobuf) to `/v1/logs`, runs three fixed log queries, and prints one
JSON line of measured evidence.

It takes the same settings as the metric workload (`SIFT_BIN`,
`WORKLOAD_REQUESTS`, `WORKLOAD_ITEMS`, `WORKLOAD_QUERIES`, `WORKLOAD_PROJECT`,
`WORKLOAD_OUT`, `WORKLOAD_BASE_MS`). `samples_written` counts log records
written, and `queried_samples` counts records returned by the queries. The
three fixed queries are log queries with no time range: all logs, logs with
`severity_number` 9, and the one record `wl-0-0`.

`check_regression.py` checks a log result against `baseline/log.json` with
the same six keys and the same rules as the metric baseline.

    bash tests/perf/log_workload.sh
    python3 -B tests/perf/check_regression.py <result file> tests/perf/baseline/log.json 60

# Trace workload

`trace_workload.sh` starts a local `sift`, writes a fixed trace workload as
OTLP traces (protobuf) to `/v1/traces`, reads the written traces back with
`GET /api/v1/traces/{trace_id}`, and prints one JSON line of measured evidence.
Each request writes one trace, so `WORKLOAD_REQUESTS` is the number of traces
and `WORKLOAD_ITEMS` is the number of spans in each trace.

It takes the same settings as the metric workload, except
`WORKLOAD_KEEP_RESPONSES`. `samples_written` counts spans written, and
`queried_samples` counts spans returned by the trace reads. Each read uses the
trace of request `k % requests`.

`check_regression.py` checks a trace result against `baseline/trace.json` with
the same six keys and the same rules as the metric baseline. The CI step does
not use that file any more: `baseline/trace.json` stays in the repository, but
the CI step `trace regression check` does not compare with it.

CI builds the base commit (`HEAD^`) and the head commit, runs
`trace_workload.sh` for base and head alternately, five times each, and takes
the median of each side. `median_result.py <output file> <result file> ...`
takes an odd number of results (3 or more), writes the median of the six
compared keys as one JSON line (with `runs` and `cpu_seconds_runs`) and prints
the `cpu_seconds` of each run. `compare_trace.py <head median> <base median> 60`
checks the head median against the base median: head may be at most 160
percent of base for the latency, memory and CPU keys, and at least 40 percent
of base for throughput. It prints both medians and the ratio of each key, and
writes them to the job summary.

    for i in 1 2 3 4 5; do
      SIFT_BIN=/path/to/base/sift WORKLOAD_OUT=/path/to/trace-base-$i.json bash tests/perf/trace_workload.sh
      WORKLOAD_OUT=/path/to/trace-head-$i.json bash tests/perf/trace_workload.sh
    done
    python3 -B tests/perf/median_result.py /path/to/trace-base.json /path/to/trace-base-{1,2,3,4,5}.json
    python3 -B tests/perf/median_result.py /path/to/trace-head.json /path/to/trace-head-{1,2,3,4,5}.json
    python3 -B tests/perf/compare_trace.py /path/to/trace-head.json /path/to/trace-base.json 60
