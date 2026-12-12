# How postgres-viz speeds up wide set operations

A SQL function intersecting 80 tables with 300 columns apiece took 23.43 seconds to scan on the previous Rust build. The median fell to 447 ms after changing how the analyzer deduplicates column IDs. Both builds wrote the same snapshot after normalizing its capture timestamp.

## Why the analyzer looks at every column

```sql
SELECT product_id, region FROM east
INTERSECT
SELECT product_id, region FROM west;
```

The first output position draws its column lineage from the two `product_id` columns. Both `region` columns also affect whether a row can appear, because `INTERSECT` matches on the full row. The resolver tracks output lineage by position and gathers row dependencies into separate ordered vectors. `UNION` uses values to determine row counts through deduplication, and `EXCEPT ALL` also uses input counts to determine whether a row survives. `UNION ALL` can skip gathering projected values for row dependencies. [Set-operation resolver](../../rust/src/analysis/select_expr.rs)

An earlier change removed that unused work for `UNION ALL`. In that comparison, a 96-table, 280-column SQL function went from 13.34 seconds to 278 ms over five measured pairs. The benchmarks below start from the build that already had that change.

## Batch membership checks while preserving order

The previous `INTERSECT` path cloned each slot's ID vector and merged it one at a time. Inside `merge`, `Vec::contains` walked the destination until it found a match or reached the end.

```rust
for col in slots.iter().chain(&right) {
    merge(ids, col.ids.clone());
}
```

The new path passes the IDs by reference as a single iterator, keeping the left slots before the right slots.

```rust
merge_dependencies(ids, slots.iter().chain(&right).flat_map(|col| &col.ids));
```

Small destinations still use a linear search. When the destination has at least 32 IDs and there is more input, the helper builds one `HashSet<&String>` for the rest of the batch. The vector keeps its existing prefix and receives new IDs in first-seen order. The hash set only answers membership queries, so its iteration order never affects the result.

```rust
let mut seen: HashSet<_> = out.iter().collect();
let additions: Vec<_> = std::iter::once(id)
    .chain(ids)
    .filter(|id| seen.insert(*id))
    .cloned()
    .collect();
out.extend(additions);
```

Here `id` is the input item that triggered the switch. `seen` borrows the strings already in `out`, so the helper gathers owned additions before extending that vector. Rust can end the borrow after `collect`. Only IDs that will be appended get cloned. Row existence and count merges, and the dependency pass for `SELECT *`, also use the helper.

At the top `INTERSECT` node of the 80-table fixture, the value merge starts with 23,700 IDs from the left subtree. It revisits those IDs and encounters 300 new ones. The old loop makes about 288 million ID comparisons and clones 24,000 strings in that merge alone. The new loop seeds the set with 23,700 entries, calls `insert` 24,000 times and clones the 300 additions. These are counts for one merge. The tree still processes intermediate nodes, and the scan also parses SQL and writes the snapshot.

`wide_dependencies_append_only_first_occurrences_in_input_order` starts with a populated destination and checks exact order across the switch to hashing, including duplicate IDs. `set_operations_distinguish_column_lineage_from_row_dependencies` checks the ordered output, existence and count vectors for all four variants. [Merge test](../../rust/src/analysis/select_expr.rs) and [resolver test](../../rust/src/analysis/query.rs)

## Full CLI measurements

Both release builds used Rust 1.97.1 and the same local Docker PostgreSQL 16 server on arm64 macOS. Runs used warmed databases and alternated build order. The figures include connecting, catalog capture, parsing, analysis and durable snapshot writes. Values are median wall milliseconds with observed ranges in brackets.

| Fixture | Pairs | Before | After |
| --- | ---: | ---: | ---: |
| `INTERSECT` function, 80 tables x 300 columns | 3 | 23,431 [19,949-34,792] | 447 [376-472] |
| `INTERSECT` function, 48 x 300 | 5 | 5,842 [4,631-11,987] | 249 [186-865] |
| `INTERSECT` function, 20 x 300 | 7 | 735 [613-1,634] | 224 [145-496] |
| `UNION` function, 20 x 300 | 7 | 267 [259-490] | 120 [98-280] |
| `EXCEPT ALL` function, 20 x 300 | 7 | 696 [633-809] | 185 [122-218] |
| `UNION ALL` function, 20 x 300 | 7 | 142 [99-150] | 129 [98-175] |

Every timed scan of the two largest fixtures had one definition and 24,000 or 14,400 columns, relationships and parsed evidence records respectively, with no warnings or unresolved references. Normalized snapshot bytes matched on every scan of those fixtures. Host load varied, particularly in the 48-table run. The `UNION ALL` ranges overlap.

In three separate instrumented pairs, the 48-table `INTERSECT` median went from 1,609,375 to 891,821 allocation and reallocation calls, and from 108.58 to 98.83 MB requested. The 20-table `UNION ALL` median went from 367,976 to 362,161 calls while requested bytes rose from 34.52 to 34.74 MB. These counters cover cumulative requests to the parent process's Rust allocator. Peak memory, the parser worker and PostgreSQL are outside their scope.

The warehouse control initially looked 21% slower. On a repeat with 13 pairs, its medians were 117.6 and 118.5 ms. Routine and projection medians rose 3.3% and 2.1% on that repeat. All three ranges overlapped, so these runs leave small differences unresolved.

## Isolate the resolver

To separate analysis from catalog I/O and parsing, I timed the outer call in `Resolver::select` in both builds.

```rust
let start = std::time::Instant::now();
let result = self.select_with_rows(n, parent).map(|(slots, _)| slots);
eprintln!("SELECT_NS={}", start.elapsed().as_nanos());
result
```

Each function produced one timing per scan. After one warm-up pair, the median of three pairs fell from 4,275 to 51 ms for 48 tables and from 25,702 to 296 ms for 80 tables. The latter is an 87x resolver speedup. The complete scan improved 52x. Use the complete scan to estimate how long a user waits.

## Reproduce the comparison

Build `6067e5e` and `e1e2317` separately with the same release profile. Load the [fixture](../../rust/bench/README.md#wide-set-operations) from the second revision into an empty PostgreSQL database with `parts=80`, `width=300`, `routine=1` and `operation=INTERSECT`. Run the comparison harness with `--strict-wire --rounds 3`. For the 48-table run, use another empty database and five rounds. Keep `routine=1` to retain the stars in the function body.
