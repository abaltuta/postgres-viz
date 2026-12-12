# How postgres-viz tracks DISTINCT row counts

The [wide set-operation change](how-postgres-viz-speeds-up-wide-set-operations.md) sped up the analysis of `UNION ALL` and `INTERSECT`. Wrapping that same partitioned input in `SELECT DISTINCT` exposed another quadratic merge. On an 80-table fixture, the median paginated scan fell from 1,032 to 362 ms.

## What makes a row count depend on a column?

```sql
SELECT *
FROM (
    SELECT DISTINCT *
    FROM (
        SELECT * FROM part_1
        UNION ALL
        SELECT * FROM part_2
    ) feed
) deduplicated
LIMIT 100 OFFSET 10;
```

`UNION ALL` preserves duplicates. Each output column traces to its matching column in both tables. `DISTINCT` then compares complete rows, so any projected column can affect how many rows remain. The outer `OFFSET 10` can produce an empty result if ten or fewer rows remain. It therefore promotes those count dependencies to existence dependencies. postgres-viz derives these dependencies from the SQL function definition without executing it.

## Merge each stream once

The plain `DISTINCT` branch in `cardinality::finalize` cloned each projection slot's IDs and merged them using `Vec::contains`.

```rust
for slot in slots {
    merge(&mut rows.count, slot.ids.clone());
}
```

The branch now passes an entire stream to the helper already used for set operations.

```rust
merge_dependencies(&mut rows.count, slots.iter().flat_map(|slot| &slot.ids));
```

With 80 tables and 300 columns, the 300 slots contribute 80 unique IDs each. Starting at an empty destination, the old merge cloned 24,000 strings and made 287,988,000 equality checks, the sum of the preceding vector lengths. The new merge makes 496 linear checks for the first 32 IDs, seeds a hash set with those 32, and does 23,968 hash-backed insert attempts. All 24,000 IDs are new here, so all still need one clone. These counts cover the `DISTINCT` projection merge alone.

The vector retains its existing prefix. The helper uses the set to check membership and appends each new ID at its first occurrence, in slot order.

## Gather input counts when needed

Previously every select constructed a second owned input list, even if it would never use it.

```rust
let mut input_count = rows.count.clone();
merge(&mut input_count, rows.existence.clone());
```

The new `input_count` and `input_existence` closures yield borrowed IDs. Ordinary selects merge each input stream into its corresponding output vector. An ungrouped aggregate has one group even with empty input, so it skips that inheritance. A condition such as `HAVING count(*) > 0` can remove the group, so existence must still pick up the input dependencies in the original order, count first and then existence, including the applicable `WHERE` dependencies.

```rust
if aggregate_target || aggregate(&n["havingClause"]) || can_expand(a, s, &n["havingClause"]) {
    merge_dependencies(&mut rows.existence, input_count().chain(input_existence()));
}
```

The outer page now batches the inherited count IDs and avoids the unused copy. The `nested_distinct_keeps_inherited_dependencies_before_new_columns` test checks exact count and existence order across `DISTINCT ON (c7)`, a wide `DISTINCT c42, src.*, c2` and an outer aggregate `HAVING`. Both vectors start with `c7, c42`, followed by the remaining columns in order. [Finalizer](../../rust/src/analysis/cardinality.rs) · [Test](../../rust/src/analysis/query.rs)

## Measurements

The baseline was `ddb156c`. Both release builds used Rust 1.97.1 on macOS arm64 with local Docker PostgreSQL 16. After warm-up, runs alternated build order. Full scans include database capture, parsing, analysis and snapshot writes. Values are median wall milliseconds with observed ranges.

| Fixture | Pairs | Before | After |
| --- | ---: | ---: | ---: |
| DISTINCT, 80 x 300 | 5 | 714 [645-981] | 312 [301-403] |
| Page, 80 x 300 | 5 | 1,032 [990-1,037] | 362 [351-373] |
| Page, 96 x 800 | 3 | 9,981 [9,943-11,111] | 1,091 [1,069-2,088] |

Every timed pair matched snapshot bytes after normalizing `capturedAt`, with no diagnostics. The 80-table cases both had 24,000 read relationships, with 48,000 parsed evidence records for DISTINCT and 72,000 for the page. The 96-table page had 76,800 relationships and 230,400 records.

Across five instrumented pairs, the median sum of the `cardinality::finalize` calls for the inner DISTINCT and outer page fell from 683.36 to 2.67 ms, or 256x. This timing excludes parsing and I/O. The full CLI improved 2.85x on that 80-table fixture. In three separate allocation pairs, parent Rust allocation and reallocation calls fell from 2,731,812 to 2,707,550, while cumulative requested bytes rose from 223.81 to 224.23 MB. The counters exclude the parser worker, PostgreSQL and peak memory.

At 20 tables by 300 columns, DISTINCT went from 128 to 103 ms and the page from 166 to 121 ms. The four-table DISTINCT and aggregate HAVING controls had overlapping ranges. The 20-table `UNION ALL` control went from 89.31 to 90.10 ms on repeat. Warehouse wall medians rose from 105.30 to 112.93 ms over nine pairs and from 107.31 to 117.63 ms over 15. Over 31 more pairs, wall medians fell from 106.88 to 105.78 ms and CPU medians from 26.53 to 26.28 ms. The warehouse ranges overlapped in all three runs.

## Reproduce

Build `ddb156c` and `4827f07` separately with the same release profile. Point `BEFORE_BIN` and `AFTER_BIN` to those binaries and `DATABASE_URL` to an empty PostgreSQL 16 database. Run these commands from the second revision.

```sh
psql -X -v ON_ERROR_STOP=1 -v parts=80 -v width=300 -v page=1 \
  -f rust/bench/distinct.sql "$DATABASE_URL"
python3 rust/bench/compare.py --before "$BEFORE_BIN" --after "$AFTER_BIN" \
  --strict-wire --rounds 5 --jsonl distinct-page.jsonl
```

Use fresh databases and log names for each case. Omit `-v page=1` for plain DISTINCT. Use `parts=96`, `width=800` and three rounds for the largest page.

For the isolated timing, use the 80-table page. Time `cardinality::finalize` in `Resolver::select_with_rows` and sum the calls with a `distinctClause` or `limitOffset` per scan. Both calls should return 24,000 count IDs. The inner query should return zero existence IDs and the outer query 24,000. See the [benchmark guide](../../rust/bench/README.md#distinct-over-partitioned-inputs).
