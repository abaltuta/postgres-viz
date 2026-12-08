# postgres-viz

Find what reads or writes a PostgreSQL column before you change it. Follow the dependency from a column through a function to a view, then inspect the SQL behind each link. A read-only scan produces a snapshot you can explore offline in a local browser, in VS Code, or from the terminal.

![Orbital map of the commerce database showing the invoice-total function and the SQL that reads billing.invoices.total.](examples/commerce/commerce-dependencies.png)

## What it can trace

Supports **PostgreSQL 16–19**.

- **Column reads and writes** across SQL and PL/pgSQL routines, including joins, CTEs, correlated subqueries, `LATERAL`, and `INSERT`, `UPDATE`, `DELETE`, and `MERGE`.
- **View column lineage** across views and materialized views when the analyzer can resolve the projection and corroborate it with the catalog.
- **Routine calls and triggers**, including unambiguous calls with named or default arguments, trigger `OLD` and `NEW` fields, and SQL inside literal `EXECUTE` strings.
- **Schema dependencies** through foreign keys, indexes, constraints, generated columns, and row-level security policies.

Version-specific coverage includes `JSON_TABLE` and `MERGE ... RETURNING` on 17+, `OLD` and `NEW` in DML `RETURNING` on 18+, and `ON CONFLICT ... DO SELECT` on 19. [Live PostgreSQL coverage](internal/integration/version_features_test.go)

Runtime-built SQL, ambiguous calls, and caller-dependent search paths can leave references unresolved. Snapshots distinguish catalog, parsed, and fallback links and include analysis diagnostics.

## Try it

[Download the latest release](https://github.com/abaltuta/postgres-viz/releases/latest) for macOS, Linux, or Windows. With mise, install and launch the demo in two commands.

```sh
mise use -g github:abaltuta/postgres-viz@0.11.4
postgres-viz demo
```

The demo needs no database. In **Object explorer**, search for `billing.invoices.total`, select **total**, then follow **Referenced by** two hops to see the invoice-total function and reporting view.

<details>
<summary>Homebrew and Scoop</summary>

```sh
brew tap abaltuta/postgres-viz https://github.com/abaltuta/postgres-viz
brew install abaltuta/postgres-viz/postgres-viz
```

```powershell
scoop bucket add postgres-viz https://github.com/abaltuta/postgres-viz
scoop install postgres-viz/postgres-viz
```

</details>

## Scan and query your database

Set `DATABASE_URL` to a PostgreSQL connection URI, then save, open, or query the snapshot.

```sh
postgres-viz scan --out database.pgviz.json
postgres-viz open database.pgviz.json
postgres-viz refs --file database.pgviz.json --column billing.invoices.total --depth 2
```

Use `find --file FILE TERM` to look up selectors for `refs --column` or `refs --object`. References are incoming by default. Use `--direction outgoing` to follow dependencies or `--json` for scripts. Limit a scan with `--schema` or `--exclude-schema`.

Snapshots contain schema names and captured SQL. Use `postgres-viz export-structure database.pgviz.json --out shared.pgviz.json` to share the graph without SQL or evidence.

Try a saved snapshot from [Commerce](examples/commerce/commerce.pgviz.json), [Simple ledger](examples/simple/simple.pgviz.json), or [Ledger routines](examples/routines/routines.pgviz.json). Editor setup is available for [VS Code](editors/vscode), [Zed](editors/zed/README.md), and [Vim](editors/vim/README.md).

## About this project

I built postgres-viz for personal use, with AI assistance on roughly 90% of the work. I share it as-is, with no guarantees about code quality or reliability.

## Development

The default build creates the Rust CLI and its Go compatibility helper together in `dist/`. Install a C toolchain and libclang for the PostgreSQL parser. On Linux, local builds also need OpenSSL development headers.

```sh
mise install
mise exec -- pnpm install --frozen-lockfile
mise exec -- pnpm build
mise exec -- pnpm typecheck
mise exec -- pnpm lint
mise exec -- pnpm smoke
```

`pnpm lint` runs Oxlint and golangci-lint. Use `mise exec -- pnpm lint:go` for Go checks only. The Go reference CLI is available through `mise exec -- pnpm build:go`. Running the default build again restores the Rust CLI in `dist/`.

Run `mise exec -- pnpm test:db` for live fixtures on PostgreSQL 16 in Docker. Set `PGVIZ_POSTGRES_MAJOR` for 17–19 or `DATABASE_URL` for a disposable server. After building, set `CHROME_BIN` to Chrome or Chromium and run `mise exec -- pnpm test:ui`.

[Contributing](collaboration.md) · [Maintainer guide](maintainers.md) · [MIT license](LICENSE)
