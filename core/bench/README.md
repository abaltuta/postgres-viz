# Go and Rust speed comparison

The historical Go-to-Rust benchmark ran the same CLI commands against one disposable PostgreSQL server and compared output. The same runner now compares any two CLI builds.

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

Build the baseline and candidate in separate checkouts using the same Rust toolchain and release profile.

```sh
mise exec -- pnpm install --frozen-lockfile
mise exec -- pnpm build
```

Create separate empty databases in a disposable local PostgreSQL 16 instance. Load [plain.sql](plain.sql), [projection.sql](projection.sql), [warehouse.sql](warehouse.sql), [routines.sql](routines.sql), and the [Commerce schema](../../examples/commerce/schema.sql) using `psql -X -v ON_ERROR_STOP=1 -f FILE "$DATABASE_URL"`. The first three scripts use psql commands to create the repeated tables and views.

```sh
python3 core/bench/compare.py \
  --before /tmp/postgres-viz-before --after /tmp/postgres-viz-after \
  --strict-wire --find feed_1 --column bench.feed_1.id --rounds 7 \
  --jsonl /tmp/pgviz-projection.jsonl
```

Point `DATABASE_URL` at each database before running the comparison and use a fresh log filename. Use `warehouse.feed_1.metric_1` for the warehouse reference query, `--find events --column track.events.actor` for the routine fixture, and `--find invoices --column billing.invoices.tenant_id` for Commerce. For [cardinality.sql](cardinality.sql), use `--find set_method_test --column public.inputs.n`.

The harness launches a fresh process for every observation. It alternates which implementation runs first, excludes the initial pair, and reports medians and ranges. Scan timing includes the database connection, capture, analysis, and durable snapshot output. Offline operations start with the same baseline snapshot file and include file read and command output. These are warm host and database measurements. Server startup and fixture creation are outside the timer.

Snapshot comparison drops only `capturedAt` and preserves array order. JSON object key order is immaterial. The harness compares reference JSON as data and find output as text. It omits speed comparisons on output mismatch and records the first differing location in the log.

Use `--strict-wire` for the rewrite parity gate. It also compares exact file,
stdout, and stderr bytes and exits with status 1 on a difference. Both
implementations write to the same temporary path, so their status messages can
be compared directly. Only the timestamp in a newly captured snapshot is
normalized in this mode.

The [record initializer fixture](record-initializers.sql) repeats one query in
512 PL/pgSQL declarations after a non-BMP character. Load it in an empty
database with psql and run the strict comparison with
`--find events --column bench.events.actor`. The scan should produce one
read relationship and 512 distinct evidence ranges for `actor`.

The [cardinality fixture](cardinality.sql) exercises native analysis of
set-returning functions, correlated subqueries, aggregates, XMLTABLE, and
ordering. Load it in its own empty PostgreSQL database and run the strict
comparison with `--find exists_test` and
`--column public.exists_test.ranged`.

The [JSON_TABLE fixture](json-table.sql) requires PostgreSQL 17 or later.
It distinguishes row-path arguments, per-column path arguments, and unused
`PASSING` values. Use `--find json_fields --column public.json_fields.two` with
the same strict native comparison in another empty database.

### Wide set operations

The [partition fixture](union-all.sql) combines tables with identical column
names and distinct source IDs. Load each variant into its own empty database.

```sh
psql -X -v ON_ERROR_STOP=1 -v parts=48 -v width=500 -f core/bench/union-all.sql "$VIEW_URL"
psql -X -v ON_ERROR_STOP=1 -v parts=96 -v width=280 -v routine=1 -f core/bench/union-all.sql "$FUNCTION_URL"
DATABASE_URL="$FUNCTION_URL" python3 core/bench/compare.py \
  --before /tmp/postgres-viz-before --after /tmp/postgres-viz-after \
  --strict-wire --rounds 5 --jsonl /tmp/pgviz-union-function.jsonl
```

Repeat with `VIEW_URL` and a fresh log. PostgreSQL expands the view's stars
into explicit column names. The SQL function retains the stars, so it spends
less time parsing the projection. Check for 24,000 parsed evidence records
on the view and 26,880 on the function, with no unresolved references.
For a quick smoke test use four tables with 32 columns and expect 128 records.

The default operation is `UNION ALL`. Set `operation` to `INTERSECT`, `UNION`
or `EXCEPT ALL` to exercise deduplication of row dependencies. For example,
the following function should produce 24,000 parsed reads and no warnings.

```sh
psql -X -v ON_ERROR_STOP=1 -v parts=80 -v width=300 -v routine=1 \
  -v operation=INTERSECT -f core/bench/union-all.sql "$INTERSECT_URL"
DATABASE_URL="$INTERSECT_URL" python3 core/bench/compare.py \
  --before /tmp/postgres-viz-before --after /tmp/postgres-viz-after \
  --strict-wire --rounds 3 --jsonl /tmp/pgviz-intersect.jsonl
```

For matched comparisons across operators use 20 tables and 300 columns in
each database. Keep the table count, width and choice of view or function
fixed when comparing two builds.

### DISTINCT over partitioned inputs

The [DISTINCT fixture](distinct.sql) combines tables with `UNION ALL`, then
deduplicates complete rows. With `page=1`, an outer query adds a limit and
offset. This exercises the handoff of row-count dependencies to another
query level. The scanner analyzes the SQL function without executing it.

```sh
psql -X -v ON_ERROR_STOP=1 -v parts=80 -v width=300 -v page=1 \
  -f core/bench/distinct.sql "$PAGE_URL"
DATABASE_URL="$PAGE_URL" python3 core/bench/compare.py \
  --before /tmp/postgres-viz-before --after /tmp/postgres-viz-after \
  --strict-wire --rounds 5 --jsonl /tmp/pgviz-page.jsonl
```

In another empty database, omit `-v page=1` for the plain DISTINCT case.
Both scans should report 24,000 read relationships and no diagnostics.
Expect 48,000 parsed evidence records for plain DISTINCT and 72,000 for
the paginated query. Each additional star references all 24,000 source
columns. Use `union-all.sql` with `-v routine=1` and the same dimensions
for a control without either outer query.
