# Rust CLI

`postgres-viz` scans PostgreSQL, reads and writes snapshot v1, serves the existing viewer, and implements `find`, `refs` and `export-structure`. The catalog reader, SQL and PL/pgSQL resolvers, evidence generator, snapshot commands and HTTP server run in Rust. PostgreSQL syntax parsing uses the C library supplied by `pg_query` 18.1.0 in a killable child process. The Rust worker also handles version-specific PostgreSQL 18 and 19 DML syntax.

## Embedding the core library

The `postgres-viz` CLI depends on `postgres-viz-core`. Library callers can pass an established `postgres::Client` to `scan` or create one with `connect(uri, |name| std::env::var_os(name))`. The latter accepts a custom environment lookup.

Pass the path to a matching `postgres-viz` executable as the final argument to `scan` and `snapshot::read_query`. Some offline column selectors need PostgreSQL parsing too. A separate worker executable can also dispatch `__native-parser` to `postgres_viz_core::parser_worker()` and reserve stdin and stdout for its protocol. Parsing stays in a killable child process.

`snapshot::read_query` validates the snapshot before the viewer starts. Use `query.review(sql)` for one migration. For a server or editor, keep one `query.reviewer()` per loaded snapshot to reuse its index and fingerprint. Replace it when the snapshot changes. The HTTP review endpoint receives only SQL and always uses the snapshot loaded by the server.

## Build and run

Run these commands from the repository root. The default build places the Rust CLI in `dist/`. Building the viewer needs the repository's Node and pnpm versions. The Rust build needs a C compiler and libclang for the PostgreSQL parser bindings.

```sh
mise exec -- pnpm install --frozen-lockfile
mise exec -- pnpm build

dist/postgres-viz demo --no-browser
dist/postgres-viz scan --schema public --out public.pgviz.json
dist/postgres-viz find --file public.pgviz.json invoice
```

`scan` reads `DATABASE_URL` when the positional connection URI is omitted. Each scan reads the server in a read-only repeatable-read transaction. SQL outside the Rust resolver's coverage returns an error, for example some views in `information_schema`. Snapshot writes use a synced temporary file and atomic rename.

## Parity ledger

| Workflow | Native coverage and verification |
| --- | --- |
| Catalog | The CLI uses version-aware catalog SQL. Fixtures cover database identity, schema include/exclude filters, foreign-key filtering, system columns and hidden catalog entries. |
| SQL | Views, SQL-language and SQL-standard routines, nested queries, recursive and data-modifying CTEs, joins, aggregates, windows, set operations, casts, positional and named arguments, overloads, composite types, system columns, table functions, JSON_TABLE, XMLTABLE and DML. Fixtures check column lineage, catalog reclassification, evidence spans, and diagnostic order. |
| PL/pgSQL | The native statement walker handles scopes, declaration recovery, composite and transition records, mutations, procedure arguments, control flow and lexical fallback after parse errors. The recorded PostgreSQL 16 integration corpus includes 37 distinct PL/pgSQL routine owners. |
| Policies, indexes and triggers | The resolver analyzes whole-row references in predicates, nested queries, expression and partial indexes and exclusion constraints. |
| Snapshot commands | The encoder preserves field order and uses Serde JSON string escaping. The reader trusts the recorded routine kind. Column selectors try exact names before clipping each identifier to 63 bytes at a UTF-8 boundary. |
| Viewer | The executable embeds the existing viewer assets and opens its loopback server. The CLI interaction suite covers browser startup, file serving and shutdown. |
| Connections | Rust handles standard URIs, environment precedence, service files, pgpass, ordered failover, primary and standby selection, TLS, and unencrypted PEM PKCS#8 client keys. |
| Distribution | Local CLI builds, CLI ZIPs and platform VSIX packages ship a single executable. |

Before removing the previous CLI, the integration runner compared **119 capture variants** across PostgreSQL 16–19. It compared snapshot bytes after replacing the capture timestamp, and also compared `refs` output, exit status, stdout and stderr. Earlier migration checks covered **3,661 offline CLI comparisons** on five snapshots and fourteen additional escaped-selector cases.

Connection settings that require an unsupported protocol version or authentication method fail with a connection error. This includes `require_auth`, Kerberos settings, and `sslcertmode=require`. The driver cannot verify that the server requested the client certificate.

The timing protocol and release results are in the [speed comparison](../core/bench/README.md).

## Run the tests

```sh
mise exec -- pnpm smoke
PGVIZ_POSTGRES_MAJOR=16 mise exec -- pnpm test:db
```

Choose `17`, `18` or `19` for the other supported server majors. The runner starts and cleans up its own database container when `DATABASE_URL` is unset.
