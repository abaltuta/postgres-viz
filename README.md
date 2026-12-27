# postgres-viz

Find what reads or writes a PostgreSQL column before you change it. Follow the dependency from a column through a function to a view, then inspect the SQL behind each link. A read-only scan produces a snapshot you can explore offline in a local browser, in VS Code, or from the terminal.

![Three-hop dependency map from billing.net to reporting.receivables, with the call to billing.invoice_total highlighted in the SQL for reporting.open_invoices.](examples/commerce/commerce-dependencies.png)

## What it can trace

Supports **PostgreSQL 16–19**.

- **Column reads and writes** across SQL and PL/pgSQL routines, including joins, CTEs, correlated subqueries, `LATERAL`, and `INSERT`, `UPDATE`, `DELETE`, and `MERGE`.
- **View column lineage** across views and materialized views when the analyzer can resolve the projection and corroborate it with the catalog.
- **Routine calls and triggers**, including unambiguous calls with named or default arguments, trigger `OLD` and `NEW` fields, and SQL inside literal `EXECUTE` strings.
- **Schema dependencies** through foreign keys, indexes, constraints, generated columns, and row-level security policies.

Version-specific coverage includes `JSON_TABLE` and `MERGE ... RETURNING` on 17+, `OLD` and `NEW` in DML `RETURNING` on 18+, and `ON CONFLICT ... DO SELECT` on 19.

Runtime-built SQL, ambiguous calls, and caller-dependent search paths can leave references unresolved. Snapshots distinguish catalog, parsed, and fallback links and include analysis diagnostics.

## Try it

[Download the latest release](https://github.com/abaltuta/postgres-viz/releases/latest) for macOS, Linux, or Windows.

### mise

```sh
mise use -g github:abaltuta/postgres-viz@0.24.2
```

### Homebrew

```sh
brew tap abaltuta/postgres-viz https://github.com/abaltuta/postgres-viz
brew install abaltuta/postgres-viz/postgres-viz
```

### Scoop

```powershell
scoop bucket add postgres-viz https://github.com/abaltuta/postgres-viz
scoop install postgres-viz/postgres-viz
```

### Run the demo

```sh
postgres-viz demo
```

The demo needs no database. In **Object explorer**, search for `billing.invoices.total`, select **total**, then follow **Referenced by** two hops to see the invoice-total function and reporting view.

To keep tracing a dependency, select a path in **Object explorer** or **Visual neighborhood**. Each hop shows its evidence and an **Explore** button. For example, search for `reporting.receivables.outstanding`, select **outstanding**, choose **Depends on** and **2 hops**, then select the path to `billing.invoices.id`. Use **Explore reporting.open_invoices.amount** to continue from the intermediate column, or **Explore billing.invoices.id** to start from the invoice ID.

Press **Cmd+K** or **Ctrl+K** to switch views or find an object or column. Try `billing.net(numeric)` in **Map**, then switch to **Routes** to follow a shortest path to `reporting.receivables`. Choose up to six hops. Grouping by object includes dependencies on its columns. Choose **Exact endpoints** to keep column references separate.

The initial route follows the hop limit. Select a destination or inspect a hop to pin the route across **Map** and **Routes**. If several shortest paths exist, use **Route via** to change one branch while keeping earlier choices where possible. **View trace JSON** exports the displayed route and its evidence. Review the SQL before sharing.

Use **Schema overview** for the full schema dependency grid. In the separate **Schema focus** tab, choose `billing` to see which schemas use it and which schemas it uses. Select a neighbor, then an object pair, and choose **Inspect in Map** to follow that dependency.

## Scan and query your database

Set `DATABASE_URL` to a PostgreSQL connection URI, then save, open, or query the snapshot.

```sh
postgres-viz scan --out database.pgviz.json
postgres-viz open database.pgviz.json
postgres-viz refs --file database.pgviz.json --column billing.invoices.total --depth 2
```

Use `find --file FILE TERM` to look up selectors for `refs --column` or `refs --object`. References are incoming by default. Use `--direction outgoing` to follow dependencies or `--json` for scripts.

Repeat `--schema NAME` to select tables and views from multiple schemas. Omit it for the default selection. Schema names must be nonempty. For a name that starts with dashes, use `--schema=--name`.

A scan follows linked routines across schemas and can include their SQL definitions. In Commerce, `--schema reporting` also captures `billing.invoice_total` because a reporting view calls it. Add `--exclude-schema billing` to skip routines in that schema. If you include and exclude the same schema, inclusion wins.

Foreign keys appear only when both tables are in scope. Use `--no-fks` to omit both the constraints and their relationships.

Pass the second field of a `find` result unchanged to `refs` or `impact`. Use `--column` for column results and `--object` for all other kinds. For names containing control characters such as tabs or line breaks, `find` prefixes a JSON string with `@`. If multiple objects or multiple columns share a label, `find` returns their snapshot IDs prefixed with `@id:`. In a shell, preserve the double quotes with single quotes, as in `--object '@id:"f123"'` or `--column '@id:"c42"'`. Escaped selectors use JSON syntax. Regenerate selectors that used Go-specific escapes with `find`.

To share the graph, write a redacted copy of the snapshot.

```bash
postgres-viz redact database.pgviz.json --out shared.pgviz.json
```

`redact` removes SQL definitions, object details, evidence, diagnostics and the database identity. Database, schema, object and column names remain visible.

Version 1 snapshots have no redaction marker. When a full capture is indistinguishable from a redacted snapshot, `diff` reports unknown diagnostic counts, `impact` adds a notice and migration review sets `partial` to true.

Try a saved snapshot from [Commerce](examples/commerce/commerce.pgviz.json), [Simple ledger](examples/simple/simple.pgviz.json), or [Ledger routines](examples/routines/routines.pgviz.json). Editor setup is available for [VS Code](editors/vscode), [Zed](editors/zed/README.md), and [Vim](editors/vim/README.md).

### Review the impact of a change

Use `impact` to follow all reachable recorded links in a saved snapshot before changing a table or renaming a column.

```sh
postgres-viz impact --file examples/commerce/commerce.pgviz.json --object billing.invoices
postgres-viz impact --file examples/commerce/commerce.pgviz.json --column sales.orders.tenant_id --json
```

The table check starts from the object, its columns and its direct child objects, including indexes and constraints. The column check starts from that column alone. In Commerce, the third hop from `sales.orders.tenant_id` reaches `reporting.receivables.tenant_id` through the invoices table and the open-invoices view.

Incoming links show what depends on the selection. Use `--direction outgoing` to follow dependencies upstream. Each recorded link appears once, with its distance from the starting set. Use `--depth N` to limit the traversal to a positive number of hops. Use `refs` for one- or two-hop paths with SQL evidence.

Why can a table have zero references and still have dependents? In the [Commerce example](examples/commerce/commerce.pgviz.json), try `--object billing.invoices --depth 1` with both commands.

| Command | Where the search starts | Result |
|---|---|---|
| `refs` | Just the table ID | 0 paths |
| `impact` | The table, its columns and direct child objects | 22 links from 11 starting points |

For example, the primary key points to the `tenant_id` column. Use `refs --column billing.invoices.tenant_id` to see paths to that column. The viewer's **Group by object** mode groups columns under their owners. Choose **Exact endpoints** to follow individual IDs.

For scripts, `--json` returns the starting endpoints in `scope`, the recorded relationships in `links`, and a `truncated` flag indicating whether the depth limit left links unexplored. The report omits SQL definitions and snippets but includes schema names and unresolved identifiers.

An empty result means no recorded links in that direction. For a computed view column, inspect its owning view separately for calls that the analyzer could only establish at view level. Diagnostics cover the entire snapshot. If an unresolved reference has possible targets, the report lists them separately and marks candidates in the starting set with `[in scope]` (`inScope` in JSON). Traversal follows confirmed links only. Redacted snapshots omit diagnostics, so empty counts in a shared file cannot establish complete analysis.

In VS Code, select a qualified column name and run **postgres-viz: Check Column Impact**. Confirm the name and choose a local snapshot to open the incoming report.

### Explain a specific dependency

```sh
postgres-viz impact --file examples/commerce/commerce.pgviz.json \
  --column billing.invoices.id --to-column reporting.receivables.outstanding
postgres-viz impact --file examples/commerce/commerce.pgviz.json \
  --object 'billing.invoice_total(bigint, bigint)' --to-object reporting.open_invoices
```

Use `--to-column` or `--to-object` for one shortest path to an exact destination. The first example follows two recorded selections through `reporting.open_invoices.amount`. For an upstream search, swap the endpoints and add `--direction outgoing`. The links appear in traversal order and retain the recorded source, target and provenance. A foreign key shows a dependency and does not establish that a value was copied.

In JSON, `destination` identifies the requested endpoint. If `found` is true and `links` is empty, the destination was already in the starting scope. If `found` is false, check `truncated` before concluding that there is no recorded path. A depth limit can leave part of the graph unexplored.

For a broader review before retiring a routine, use an incoming object check.

```sh
postgres-viz impact --file examples/commerce/commerce.pgviz.json \
  --object 'billing.invoice_total(bigint, bigint)' --object-scope
```

The routine has a recorded caller, `reporting.open_invoices`. Its consumers reference individual columns. `--object-scope` also explores the columns of reached views and materialized views at the same depth, surfacing `reporting.receivables` at hop two. This is a conservative review of possible impact. It cannot establish which column uses the routine. JSON lists the extra starting points in `scopeExpansions`, separately from recorded `links`. Scope expansion cannot be combined with a path destination.

### Review a migration before running it

Open **Migration review** in the viewer launched by `postgres-viz demo` or `postgres-viz open FILE`. Paste SQL or choose a migration file. Expand an affected item to see how it depends on the changed object. With Commerce, try the following statement.

```sql
ALTER TABLE billing.invoices ALTER COLUMN total TYPE integer USING total::integer;
```

The generated balance column and the SQL function that reads the total are potential blockers. The reporting views are downstream consumers. The review identifies what to inspect without executing SQL or accessing the database.

```sh
postgres-viz review --file database.pgviz.json migration.sql
postgres-viz review --file database.pgviz.json --json - < migration.sql
```

The version 1 JSON report includes the snapshot SHA-256, ordered changes with zero-based UTF-8 byte ranges, and affected endpoints sorted by hop count and ID. Follow `viaId` to the changed target for one shortest dependency path. When paths are equally short, review prefers confirmed paths and preserves direct evidence of potential blockers. Each step includes the actual recorded relationship and its provenance. A `possible` step may rely on object-level grouping or fallback provenance. An `effect` such as `potential_blocker` or `check_index` is a review prompt. Actual errors, expression results, row counts and data conversions require separate verification.

Use schema-qualified targets. Supported operations include changing a column type, dropping a column, dropping tables or views (including materialized views), and replacing existing views and functions with supported built-in argument types. All statements are evaluated against the original snapshot. The analyzer does not simulate earlier statements, resolve new dependencies, or run function bodies.

Check `partial` and `issues` for unsupported actions, missing or ambiguous targets and snapshot diagnostics. Statement and action numbers start at 1. In a single `ALTER TABLE` with several changes, each change has its own action number. Snapshot-wide issues have neither number. An empty list cannot establish safety. Invalid SQL or exceeding the limits of 1 MiB of SQL, 256 actions or 5,000 affected endpoints fails the request.

### Connect an MCP client

Configure a stdio server with a fixed local snapshot. Use absolute paths when the client has a different working directory.

```json
{
  "mcpServers": {
    "postgres-viz": {
      "command": "postgres-viz",
      "args": ["mcp", "--file", "/path/to/database.pgviz.json"]
    }
  }
}
```

Call `review_migration` with `{"sql":"ALTER TABLE billing.invoices ALTER COLUMN total TYPE integer;"}`. Check `isError` before reading the result. A successful call returns the CLI JSON in `structuredContent` and as text, even when the review is partial. The 1 MiB SQL limit applies to decoded UTF-8. Each JSON request line can use up to 6 MiB plus 64 KiB to allow for escaping and protocol fields.

The tool accepts only SQL text and never opens a database connection. Restart the server to load a different snapshot. Reports include database and object names, so use a snapshot appropriate for your agent.

### Compare two saved snapshots

```sh
postgres-viz diff before.pgviz.json after.pgviz.json
postgres-viz diff before.pgviz.json after.pgviz.json --definitions --json --check
```

Use the same schema filters and foreign key setting for both captures. Snapshots don't record `--no-fks`, so changing that option can look like adding or removing constraints.

The comparison matches objects by their names, kinds and parents, including routine signatures. It compares columns and recorded relationships across databases even when local IDs, timestamps or array order change. A rename appears as a removal and an addition.

By default the comparison covers structure. Add `--definitions` to check captured SQL text for changes, including formatting and constraint definitions such as composite primary key order. The generic `FOREIGN KEY` label doesn't count as a definition. Reports name the affected owners and omit SQL bodies, snippets and diagnostic text. Names and types are still visible. A snapshot can only show what was captured. For example, an expression change that preserves the same dependencies is invisible if the expression was never saved.

JSON output separates `changes` from `coverage`. A column type or position change appears as a removal and an addition. A `null` warning or unresolved count means the file lacks enough information to tell whether diagnostics were stripped.

With `--definitions`, check coverage even when there are no changes. For objects shared by both snapshots, `comparedDefinitions` counts SQL pairs, `unavailableDefinitions` counts owners with SQL on only one side, and `missingDefinitions` counts views, materialized views, routines, indexes and policies with SQL absent from both sides. All three counts are `null` when definition comparison is disabled.

For CI, `--check` exits with status 2 when the comparison finds changes, 0 when it finds none, and 1 on error. Without `--check`, a successful comparison exits with status 0 either way. Coverage differences alone do not trigger status 2.

Use `postgres-viz diff before.pgviz.json after.pgviz.json --require-definitions --check` when CI must compare SQL. This implies `--definitions` and exits 1 if no shared definitions can be compared, a shared owner has SQL on only one side, or a compared definition is blank. Shared views, materialized views, routines, indexes and policies also fail this check if both files omit their SQL. Other objects such as tables and triggers may legitimately have no captured SQL. New and removed objects are structural changes.

## About this project

I built postgres-viz for personal use, with AI assistance on roughly 90% of the work. I share it as-is, with no guarantees about code quality or reliability.

## Development

The Cargo workspace contains the [CLI](cli/README.md) (`postgres-viz`) and the [core library](core/src/lib.rs) (`postgres-viz-core`). The CLI handles command dispatch, files, the viewer server and the parser worker entry point. The library scans PostgreSQL, resolves dependencies and queries snapshots.

The default build creates the Rust CLI in `dist/`. Install a C toolchain and libclang for the PostgreSQL parser. On Linux, local builds also need OpenSSL development headers.

```sh
mise install
mise exec -- pnpm install --frozen-lockfile
mise exec -- pnpm build
mise exec -- pnpm typecheck
mise exec -- pnpm lint
mise exec -- pnpm format:check
mise exec -- pnpm smoke
```

After installing dependencies, `mise run check` runs type checking, lint, formatting checks and the smoke suite, which builds the viewer and CLI. At most once a week it checks the default `target/debug` directory and runs `cargo clean --profile dev` if it exceeds 20 GiB. Cleanup skips CI, custom Cargo target or build directories, and symlinked target or debug directories. Release builds are preserved.

Development builds keep limited debug information for workspace code. Dependencies and tests omit it by default. To enable full debug information for workspace code temporarily, run one of these commands after building the viewer.

```sh
CARGO_PROFILE_DEV_DEBUG=2 mise exec -- cargo build
CARGO_PROFILE_TEST_DEBUG=2 mise exec -- cargo test
```

Run `mise exec -- pnpm test:db` for live fixtures on PostgreSQL 16 in Docker. Set `PGVIZ_POSTGRES_MAJOR` for 17–19 or `DATABASE_URL` for a disposable server. After building, set `CHROME_BIN` to Chrome or Chromium and run `mise exec -- pnpm test:ui`.

[Contributing](collaboration.md) · [Maintainer guide](maintainers.md) · [MIT license](LICENSE)
