# Go and Rust speed comparison

The benchmark runs the same CLI commands against one disposable PostgreSQL server. Every measured command uses strict output comparison. All six Rust fixtures run with `PGVIZ_ANALYZER=native`.

## Results

PostgreSQL 16 on local Docker, macOS arm64, Go 1.26.10, Rust 1.97.1. Seven measured observations per implementation and workload. Values are median wall milliseconds, with minimum and maximum in brackets.

| Scan workload | Go | Rust | Rust / Go |
| --- | ---: | ---: | ---: |
| 256 plain tables | 65.97 [62.49–69.15] | 66.08 [62.21–71.57] | 1.002 |
| 256 tables and 256 direct projection views | 339.28 [335.39–390.17] | 82.23 [79.73–119.60] | 0.242 |
| 96 warehouse tables and 96 computed views | 499.95 [492.89–536.56] | 213.62 [191.23–230.69] | 0.427 |
| Six routines and a joined view | 305.35 [301.21–350.06] | 59.29 [56.72–95.20] | 0.194 |
| Commerce | 313.05 [305.95–347.40] | 71.52 [67.45–109.81] | 0.228 |
| Cardinality, DISTINCT ON and composite methods | 306.93 [303.55–349.90] | 69.03 [62.63–104.61] | 0.225 |

Median scan time fell by 76% on projections, 57% on the warehouse, 81% on the routine fixture and 77% on Commerce. Each timing includes database capture, analysis, and snapshot writes. Plain-table scans, which avoid parser work on both sides, took about 66 ms each.

On the identical warehouse snapshot, median `find` time fell from 60.10 to 37.69 ms, `refs --json` from 56.64 to 38.86 ms, and structural export from 59.25 to 57.73 ms. The current runs measure elapsed time.

An earlier prototype had a three-pair projection control with `PGVIZ_PARSER_CACHE=off`. Median scan time was 638.34 ms for Go and 84.11 ms for that Rust build. Host process-tree RSS, sampled every 2 ms and summed across simultaneously resident processes, peaked at a median of 338.0 MB for Go and 19.2 MB for Rust. The Go figure includes its parser worker and may count shared pages twice. The measurement covered the CLI process trees, with caching disabled throughout.

## Reproduce

Build both CLIs in release mode. The helper is needed for mixed-mode scans. For native-only checks, `PGVIZ_ANALYZER=native` rejects queries outside the native analyzer’s coverage.

```sh
mise exec -- pnpm install --frozen-lockfile
mise exec -- node esbuild.mjs
CGO_ENABLED=0 mise exec -- go build -trimpath -ldflags='-s -w' -o /tmp/postgres-viz-go .
mise x rust@1.97.1 -- cargo build --locked --release --manifest-path rust/Cargo.toml
CGO_ENABLED=0 mise exec -- go build -trimpath -ldflags='-s -w' \
  -o rust/target/release/postgres-viz-analyzer ./rust/compat
```

Create separate empty databases in a disposable local PostgreSQL 16 instance. Load [plain.sql](plain.sql), [projection.sql](projection.sql), [warehouse.sql](warehouse.sql), [routines.sql](routines.sql), and the [Commerce schema](../../examples/commerce/schema.sql) using `psql -X -v ON_ERROR_STOP=1 -f FILE "$DATABASE_URL"`. The first three scripts use psql commands to create the repeated tables and views.

```sh
PGVIZ_ANALYZER=native python3 rust/bench/compare.py \
  --go /tmp/postgres-viz-go --rust rust/target/release/postgres-viz-rs \
  --strict-wire --find feed_1 --column bench.feed_1.id --rounds 7 \
  --jsonl /tmp/pgviz-projection.jsonl
```

Point `DATABASE_URL` at each database before running the comparison and use a fresh log filename. Use `warehouse.feed_1.metric_1` for the warehouse reference query, `--find events --column track.events.actor` for the routine fixture, and `--find invoices --column billing.invoices.tenant_id` for Commerce. For [cardinality.sql](cardinality.sql), use `--find set_method_test --column public.inputs.n`.

The harness launches a fresh process for every observation. It alternates which implementation runs first, excludes the initial pair, and reports medians and ranges. Scan timing includes the database connection, capture, analysis, and durable snapshot output. Offline operations start with the same Go snapshot file and include file read and command output. The Go compiler cache follows its normal per-user settings. These are warm host and database measurements. Server startup and fixture creation are outside the timer.

Snapshot comparison drops only `capturedAt` and preserves array order. JSON object key order is immaterial. The harness compares reference JSON as data and find output as text. It omits speed comparisons on output mismatch and records the first differing location in the log.

Use `--strict-wire` for the rewrite parity gate. It also compares exact file,
stdout, and stderr bytes and exits with status 1 on a difference. Both
implementations write to the same temporary path, so their status messages can
be compared directly. Only the timestamp in a newly captured snapshot is
normalized in this mode.

The [cardinality fixture](cardinality.sql) exercises native analysis of
set-returning functions, correlated subqueries, aggregates, XMLTABLE, and
ordering. Load it in its own empty PostgreSQL database and run the strict
comparison with `PGVIZ_ANALYZER=native`, `--find exists_test`, and
`--column public.exists_test.ranged`.

The [JSON_TABLE fixture](json-table.sql) requires PostgreSQL 17 or later.
It distinguishes row-path arguments, per-column path arguments, and unused
`PASSING` values. Use `--find json_fields --column public.json_fields.two` with
the same strict native comparison in another empty database.
