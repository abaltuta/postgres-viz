import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { once } from "node:events";
import { copyFile, link, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { createInterface } from "node:readline";

const name = process.platform === "win32" ? "postgres-viz.exe" : "postgres-viz";
const bin = fileURLToPath(new URL("../dist/" + name, import.meta.url));
const cwd = await mkdtemp(join(tmpdir(), "postgres-viz CLI test "));
const executable = join(cwd, name);
await copyFile(process.argv[2] ?? bin, executable);
const env = { ...process.env, DATABASE_URL: "", PATH: "" };
const runWithEnv = (env, ...args) =>
  spawnSync(executable, args, { cwd, env, encoding: "utf8", timeout: 3_000 });
const run = (...args) => runWithEnv(env, ...args);
let server;
try {
  const help = run("--help");
  assert.equal(help.status, 0, help.stderr);
  assert.match(help.stdout, /postgres-viz scan/);
  assert.match(help.stdout, /postgres-viz redact FILE --out FILE/);
  assert.match(help.stdout, /postgres-viz demo/);
  const commandHelp = run("refs", "--depth", "1", "-h");
  assert.equal(commandHelp.status, 0, commandHelp.stderr);
  assert.equal(commandHelp.stdout, help.stdout);
  for (const arg of ["--unknown", "--help"]) {
    const positional = run("demo", "--", arg);
    assert.equal(positional.status, 1);
    assert.match(positional.stderr, /demo takes no positional arguments/);
  }
  const file = join(cwd, "my catalog.pgviz.json");
  await writeFile(file, "existing snapshot");
  const failed = run("scan", "--out", file);
  assert.notEqual(failed.status, 0);
  assert.match(failed.stderr, /DATABASE_URL/);
  const malformedURI = "postgresql://private-user:private-password@[";
  for (const args of [
    [malformedURI, "--out", file],
    ["--out", file, malformedURI],
  ]) {
    const invalid = run("scan", ...args);
    assert.equal(invalid.status, 1);
    assert.match(invalid.stderr, /cannot connect to PostgreSQL/);
    assert.doesNotMatch(invalid.stderr, /private-user|private-password/);
  }
  const missingOutput = run("scan", malformedURI);
  assert.equal(missingOutput.status, 1);
  assert.match(missingOutput.stderr, /scan requires --out FILE/);
  const envConnection = runWithEnv({ ...env, DATABASE_URL: malformedURI }, "scan", "--out", file);
  assert.equal(envConnection.status, 1);
  assert.match(envConnection.stderr, /cannot connect to PostgreSQL/);
  const explicitConnection = runWithEnv(
    { ...env, DATABASE_URL: "not-a-uri" },
    "scan",
    "--out",
    file,
    malformedURI,
  );
  assert.equal(explicitConnection.status, 1);
  assert.match(explicitConnection.stderr, /cannot connect to PostgreSQL/);
  assert.equal(await readFile(file, "utf8"), "existing snapshot");
  const invalidSnapshot = run("open", file, "--no-browser");
  assert.equal(invalidSnapshot.status, 1, invalidSnapshot.stderr);
  assert.match(invalidSnapshot.stderr, /invalid snapshot JSON/);
  assert.equal(invalidSnapshot.stdout, "");
  const sql = "SELECT total FROM billing.invoices";
  await writeFile(
    file,
    JSON.stringify({
      format: "postgres-viz",
      version: 1,
      capturedAt: "2026-01-01T00:00:00Z",
      database: "demo",
      schemas: { include: null, exclude: [] },
      objects: [
        { id: "t", schema: "billing", name: "invoices", kind: "table" },
        { id: "v", schema: "billing", name: "totals", kind: "view" },
      ],
      columns: [{ id: "c", name: "total", position: 1, type: "numeric", objectId: "t" }],
      relationships: [
        { id: "r", source: "v", target: "c", kind: "selects", provenance: "catalog" },
      ],
      definitions: [{ ownerId: "v", sql }],
      evidence: [
        { id: "e", relationshipId: "r", ownerId: "v", provenance: "catalog", snippet: "" },
      ],
      diagnostics: { warnings: [], unresolved: [] },
    }),
  );
  await copyFile(file, join(cwd, "--help"));
  const references = run("refs", "--file", "--help", "--column", "billing.invoices.total");
  assert.equal(references.status, 0, references.stderr);
  assert.ok(
    references.stdout.includes(sql),
    "catalog evidence should display its captured definition",
  );
  const simple = join(cwd, "simple.pgviz.json");
  await copyFile(new URL("../examples/simple/simple.pgviz.json", import.meta.url), simple);
  const impact = (snapshot, ...args) => {
    const result = run("impact", "--file", snapshot, ...args, "--json");
    assert.equal(result.status, 0, result.stderr);
    return JSON.parse(result.stdout);
  };
  const table = impact(simple, "--object", "ledger.invoices");
  assert.equal(table.direction, "incoming");
  assert.equal(table.truncated, false);
  assert.deepEqual(
    table.links.map(({ distance, kind, targetName }) => [distance, kind, targetName]),
    [
      [1, "constrains", "ledger.invoices.id"],
      [1, "reads", "ledger.invoices.id"],
      [1, "reads", "ledger.invoices.total"],
      [2, "calls", "ledger.invoice_total(bigint)"],
    ],
  );
  const outgoing = ["--direction", "outgoing"];
  const amount = impact(simple, "--column", "ledger.invoice_summary.amount", ...outgoing);
  assert.deepEqual(amount.links, []);
  assert.equal(amount.ownerName, "ledger.invoice_summary");
  const owner = impact(simple, "--object", amount.ownerSelector, ...outgoing);
  assert.deepEqual(owner.links.map((link) => link.kind), ["calls", "reads", "reads"]);
  const commerce = fileURLToPath(new URL("../examples/commerce/commerce.pgviz.json", import.meta.url));
  const invoices = impact(commerce, "--object", "billing.invoices", ...outgoing);
  assert.ok(
    invoices.links.some(
      (link) =>
        link.distance === 1 &&
        link.kind === "fk" &&
        link.sourceName === "billing.invoices.tenant_id" &&
        link.targetName === "sales.orders.tenant_id" &&
        link.position === 1,
    ),
  );
  assert.ok(
    invoices.links.some(
      (link) =>
        link.distance === 1 &&
        link.sourceName === "billing.invoice_open_amount" &&
        link.targetName === "billing.invoices.total",
    ),
  );
  const tenant = ["--column", "sales.orders.tenant_id"];
  const full = impact(commerce, ...tenant);
  assert.ok(
    full.links.some(
      (link) =>
        link.distance === 3 &&
        link.sourceName === "reporting.receivables.tenant_id" &&
        link.targetName === "reporting.open_invoices.tenant_id",
    ),
  );
  const limited = impact(commerce, ...tenant, "--depth", "2");
  assert.equal(limited.truncated, true);
  assert.deepEqual(limited.links, full.links.filter((link) => link.distance <= 2));
  const destination = ["--to-column", "reporting.receivables.outstanding"];
  const path = impact(commerce, ...tenant, ...destination);
  assert.equal(path.found, true);
  assert.equal(path.destination.name, destination[1]);
  assert.deepEqual(path.links.map((link) => link.sourceName), [
    "billing.invoices.tenant_id",
    "reporting.open_invoices.amount",
    destination[1],
  ]);
  const short = impact(commerce, ...tenant, ...destination, "--depth", "2");
  assert.equal(short.found, false);
  assert.equal(short.truncated, true);
  assert.deepEqual(short.links, []);
  const reportPath = impact(commerce, "--column", "billing.invoices.id", ...destination);
  assert.deepEqual(reportPath.links.map((link) => link.distance), [1, 2]);
  assert.deepEqual(reportPath.links.map((link) => link.sourceName), [
    "reporting.open_invoices.amount", destination[1],
  ]);
  assert.ok(reportPath.links.every((link) => link.provenance === "parsed"));
  const routine = ["--object", "billing.invoice_total(bigint, bigint)"];
  const caller = impact(commerce, ...routine, "--to-object", "reporting.open_invoices");
  assert.equal(caller.found, true);
  assert.deepEqual(caller.links.map((link) => link.kind), ["calls"]);
  const exact = impact(commerce, ...routine, ...destination);
  assert.equal(exact.found, false);
  assert.equal(exact.truncated, false);
  const wider = impact(commerce, ...routine, "--object-scope");
  assert.equal(wider.scopeExpansions[0].objectName, "reporting.open_invoices");
  assert.ok(wider.links.some((l) => l.sourceName === "reporting.receivables" && l.distance === 2));
  assert.equal(impact(commerce, ...routine, "--object-scope", "--depth", "1").truncated, true);
  for (const flags of [
    [...tenant, "--object-scope"],
    [...routine, "--object-scope", ...outgoing],
    [...routine, "--object-scope", ...destination],
    [...tenant, ...destination, "--to-object", "reporting.receivables"],
    [...tenant, ...destination, ...destination],
    [...tenant, "--to-column="],
    [...tenant, "--to-object", "reporting.missing"],
  ]) {
    assert.equal(run("impact", "--file", commerce, ...flags).status, 1);
  }
  const routines = fileURLToPath(new URL("../examples/routines/routines.pgviz.json", import.meta.url));
  const note = ["--column", "ledger.accounts.note"];
  const empty = impact(routines, ...note);
  assert.deepEqual(empty.links, []);
  assert.equal(empty.diagnostics.warningCount, 1);
  assert.equal(empty.diagnostics.unresolvedCount, 1);
  assert.equal(empty.diagnostics.unresolved[0].identifier, "EXECUTE");
  assert.match(empty.diagnostics.unresolved[0].ownerName, /ledger\.post_deltas/);
  const text = run("impact", "--file", routines, ...note);
  assert.equal(text.status, 0, text.stderr);
  assert.match(text.stdout, /EXECUTE/);
  assert.match(text.stdout, /1 warning, 1 unresolved SQL reference\./);
  assert.ok(text.stdout.includes(`--object '${empty.ownerSelector}' --direction incoming`));
  assert.doesNotMatch(text.stdout, /INSERT INTO/);
  const regression = fileURLToPath(
    new URL("./fixtures/regression/expected.pgviz.json", import.meta.url),
  );
  const overload = ["--object", "public.child_sum(integer)"];
  const ambiguous = impact(regression, ...overload);
  assert.deepEqual(ambiguous.links, []);
  const calls = ambiguous.diagnostics.unresolved.filter((entry) => entry.identifier === "child_sum");
  const fixture = JSON.parse(await readFile(regression, "utf8"));
  const overloads = fixture.objects.filter((object) => object.name.startsWith("child_sum("));
  assert.equal(overloads.length, 2);
  assert.equal(calls.length, 2);
  for (const call of calls) {
    assert.deepEqual(
      call.candidates,
      overloads.map(({ id, name }) => ({
        id,
        name: "public." + name,
        inScope: name === "child_sum(integer)",
      })),
    );
  }
  const uncertain = run("impact", "--file", regression, ...overload);
  assert.match(uncertain.stdout, /Possible target: public\.child_sum\(integer\) \[in scope\]/);
  assert.doesNotMatch(uncertain.stdout, /child_sum\(\.\.\.\)/);
  for (const args of [
    [],
    [...note, "--object", "ledger.accounts"],
    [...note, "--depth", "0"],
    [...note, "--direction", "sideways"],
  ]) {
    const invalid = run("impact", "--file", routines, ...args);
    assert.equal(invalid.status, 1);
    assert.equal(invalid.stdout, "");
  }
  const find = (...args) => run("find", "--file", simple, ...args);
  const found = find("ICE_TOTAL");
  assert.equal(found.status, 0, found.stderr);
  assert.equal(found.stdout, "function\tledger.invoice_total(bigint)\n");
  assert.equal(find("ledger.invoices.total").stdout, "column\tledger.invoices.total\n");
  const unusual = JSON.parse(await readFile(file, "utf8"));
  unusual.columns[0].name = 'résumé\t"Q1"\n\u0007';
  const unusualFile = join(cwd, "escaped.pgviz.json");
  await writeFile(unusualFile, JSON.stringify(unusual));
  const escaped = run("find", "--file", unusualFile, "résumé");
  assert.equal(escaped.status, 0, escaped.stderr);
  const selector = escaped.stdout.trimEnd().split("\t")[1];
  assert.equal(selector, "@" + JSON.stringify('billing.invoices."résumé\t""Q1""\n\u0007"'));
  for (const command of ["refs", "impact"]) {
    const query = (...args) => run(command, "--file", simple, ...args);
    for (const args of [
      [],
      ["--column", ""],
      ["--object", "ledger.invoices", "--column", ""],
      ["--object", "ledger.invoices", "--object", "ledger.accounts"],
      ["--column", "ledger.invoices.id", "--column", "ledger.invoices.total"],
    ]) {
      assert.ok(
        query(...args).stderr.includes(
          `${command} requires --file and exactly one of --column or --object`,
        ),
      );
    }
    const source = ["--object", "ledger.invoices", "--json"];
    const defaults = query(...source);
    assert.equal(defaults.status, 0, defaults.stderr);
    const depth = command === "refs" ? ["--depth", "2"] : [];
    assert.equal(query(...source, "--direction", "incoming", ...depth).stdout, defaults.stdout);
    assert.match(
      query(...source, "--depth", "bad").stderr,
      command === "refs" ? /--depth must be 1 or 2/ : /--depth must be a positive integer/,
    );
    const result = run(command, "--file", unusualFile, "--column", selector, "--json");
    assert.equal(result.status, 0, result.stderr);
    assert.equal(JSON.parse(result.stdout).column.name, unusual.columns[0].name);
  }
  const noMatch = find("ledger.*");
  assert.equal(noMatch.status, 0, noMatch.stderr);
  assert.equal(noMatch.stdout, "No matching objects or columns.\n");
  for (const args of [[], [""], ["a", "b"]]) assert.equal(find(...args).status, 1);
  const objectArgs = ["refs", "--file", simple, "--object", found.stdout.trimEnd().split("\t")[1]];
  const objectResult = run(...objectArgs, "--json");
  assert.equal(objectResult.status, 0, objectResult.stderr);
  const objectRefs = JSON.parse(objectResult.stdout);
  assert.equal(objectRefs.object.kind, "function");
  assert.equal(objectRefs.column, undefined);
  assert.equal(objectRefs.paths[0][0].sourceName, "ledger.invoice_summary");
  assert.match(objectRefs.paths[0][0].evidence[0].snippet, /invoice_total/);
  assert.match(run(...objectArgs).stdout, /^ledger\.invoice_total\(bigint\)\n/);
  assert.notEqual(run(...objectArgs, "--column", "ledger.invoices.total").status, 0);
  const refArgs = ["refs", "--file", simple, "--column", "ledger.invoices.total", "--json"];
  assert.equal(run(...objectArgs, "--direction", "incoming", "--json").stdout, objectResult.stdout);
  const outgoingArgs = ["--object", "ledger.invoice_summary", "--direction", "outgoing"];
  for (const depth of ["1", "2"]) {
    const result = run("refs", "--file", simple, ...outgoingArgs, "--depth", depth, "--json");
    assert.equal(result.status, 0, result.stderr);
    const paths = JSON.parse(result.stdout).paths;
    assert.deepEqual(paths.map(path => path.map(h => h.targetName)), [
      ["ledger.invoice_total(bigint)"],
      ...(depth === "1" ? [] : [
        ["ledger.invoice_total(bigint)", "ledger.invoices.id"],
        ["ledger.invoice_total(bigint)", "ledger.invoices.total"],
      ]),
    ]);
    assert.deepEqual(paths[0][0], objectRefs.paths[0][0]);
  }
  assert.match(run("refs", "--file", simple, ...outgoingArgs).stdout, /^ledger\.invoice_summary\n/);
  assert.deepEqual(JSON.parse(run(...refArgs, "--direction", "outgoing").stdout).paths, []);
  assert.equal(run(...refArgs, "--direction", "outgoing", "--json=false").stdout, "No recorded outgoing references.\n");
  for (const value of ["", "both"]) {
    const result = run(...refArgs, "--direction", value);
    assert.equal(result.status, 1);
    assert.match(result.stderr, /--direction must be incoming or outgoing/);
  }
  const marked = JSON.parse(await readFile(simple, "utf8"));
  const marker = "private_sql_literal_7ea2";
  for (const object of marked.objects) object.detail = marker;
  for (const definition of marked.definitions) definition.sql += " /* " + marker + " */";
  for (const proof of marked.evidence) proof.snippet = marker;
  marked.diagnostics.warnings = [marker];
  marked.diagnostics.unresolved = [
    { ownerId: marked.objects[0].id, reason: marker, identifier: marker, snippet: marker },
  ];
  const original = JSON.stringify(marked);
  const privateFile = join(cwd, "private.pgviz.json");
  const sharedFile = join(cwd, "redacted.pgviz.json");
  await writeFile(privateFile, original);
  const privateImpact = impact(privateFile, "--object", "ledger.invoices");
  assert.equal(privateImpact.diagnostics.warningCount, 1);
  assert(!("detail" in privateImpact.object));
  assert.deepEqual(privateImpact.links, table.links);
  assert.match(run("redact", privateFile).stderr, /redact requires --out FILE/);
  const redaction = run("redact", privateFile, "--out", sharedFile);
  assert.equal(redaction.status, 0, redaction.stderr);
  const shared = await readFile(sharedFile, "utf8");
  const sharedImpact = impact(sharedFile, "--object", "ledger.invoices");
  assert.deepEqual(sharedImpact.links, table.links);
  assert.ok(sharedImpact.diagnostics.notice);
  assert(!JSON.stringify(sharedImpact).includes(marker));
  const sharedFind = run("find", "--file", sharedFile, "invoice");
  assert.equal(sharedFind.status, 0, sharedFind.stderr);
  assert.equal(sharedFind.stdout, find("invoice").stdout);
  const sharedOutgoing = run("refs", "--file", sharedFile, ...outgoingArgs, "--json");
  assert.equal(sharedOutgoing.status, 0, sharedOutgoing.stderr);
  const sharedPaths = JSON.parse(sharedOutgoing.stdout).paths;
  assert.equal(sharedPaths.length, 3);
  assert(sharedPaths.flat().every(hop => hop.evidence.length === 0));
  const sharedObject = run("refs", "--file", sharedFile, "--object", "ledger.invoice_total(bigint)", "--json");
  assert.equal(sharedObject.status, 0, sharedObject.stderr);
  assert.equal(JSON.parse(sharedObject.stdout).paths[0][0].id, objectRefs.paths[0][0].id);
  assert(!shared.includes(marker));
  const graph = JSON.parse(shared);
  assert.deepEqual(
    graph.objects,
    marked.objects.map(({ detail: _detail, ...object }) => object),
  );
  assert.deepEqual(graph.columns, marked.columns);
  assert.deepEqual(graph.relationships, marked.relationships);
  assert.deepEqual(graph.definitions, []);
  assert.deepEqual(graph.evidence, []);
  assert.deepEqual(graph.diagnostics, { warnings: [], unresolved: [] });
  const after = join(cwd, "after migration.pgviz.json");
  const compare = (before, ...flags) => run("diff", before, after, ...flags);
  const recaptured = JSON.parse(await readFile(commerce, "utf8"));
  recaptured.capturedAt = "2026-02-01T00:00:00Z";
  recaptured.database = "staging";
  const localIds = [
    "id", "objectId", "ownerId", "parentId", "constraintId", "source", "target", "relationshipId",
  ];
  for (const key of ["objects", "columns", "relationships", "definitions", "evidence"]) {
    for (const row of recaptured[key].reverse()) {
      for (const field of localIds) {
        if (row[field]) row[field] = "new-" + row[field];
      }
    }
  }
  await writeFile(after, JSON.stringify(recaptured));
  const unchanged = compare(commerce, "--json", "--check", "--definitions");
  assert.equal(unchanged.status, 0, unchanged.stderr);
  assert.deepEqual(JSON.parse(unchanged.stdout).changes, []);
  const removed = recaptured.relationships.find((edge) => edge.kind === "reads");
  recaptured.relationships = recaptured.relationships.filter((edge) => edge !== removed);
  recaptured.evidence = recaptured.evidence.filter((e) => e.relationshipId !== removed.id);
  await writeFile(after, JSON.stringify(recaptured));
  const drift = compare(commerce, "--json", "--check");
  assert.equal(drift.status, 2, drift.stderr);
  const changes = JSON.parse(drift.stdout).changes;
  assert.equal(changes.length, 1);
  assert.equal(changes[0].action, "removed");
  assert.equal(changes[0].relationship.kind, "reads");
  assert(!drift.stdout.includes(removed.id));
  const report = compare(commerce);
  assert.equal(report.status, 0, report.stderr);
  assert.match(report.stdout, /reads/);
  assert.equal(report.stdout, compare(commerce).stdout);
  await writeFile(after, original);
  assert.equal(compare(simple, "--check").status, 0);
  for (const flags of [[], ["--json"]]) {
    const bodies = compare(simple, "--definitions", "--check", ...flags);
    assert.equal(bodies.status, 2, bodies.stderr);
    assert(!bodies.stdout.includes(marker));
    assert(!bodies.stderr.includes(marker));
    if (flags.length) {
      const { changes, coverage } = JSON.parse(bodies.stdout);
      assert.equal(changes.length, marked.definitions.length + 1);
      assert.ok(changes.some((change) => change.owner.name === "invoices_pkey"));
      assert.ok(changes.every((change) => change.kind === "definition"));
      assert.equal(coverage.after.unresolved, 1);
    }
  }
  const redacted = compare(sharedFile, "--json", "--check");
  assert.equal(redacted.status, 0, redacted.stderr);
  assert.equal(JSON.parse(redacted.stdout).coverage.before.unresolved, null);
  const strict = ["--require-definitions", "--check", "--json"];
  assert.equal(compare(simple, ...strict).status, 2);
  assert.equal(compare(privateFile, ...strict).status, 0);
  const missingSql = compare(sharedFile, ...strict);
  assert.equal(missingSql.status, 1);
  assert.equal(missingSql.stdout, "");
  assert.match(missingSql.stderr, /definitions.*only one side/);
  assert(!missingSql.stderr.includes(marker));
  const noSql = run("diff", sharedFile, sharedFile, ...strict);
  assert.equal(noSql.status, 1);
  assert.match(noSql.stderr, /no comparable definitions/i);
  const partial = { ...marked, evidence: [], definitions: marked.definitions.slice(1) };
  await writeFile(after, JSON.stringify(partial));
  const bothPartial = compare(after, ...strict);
  assert.equal(bothPartial.status, 1);
  assert.match(bothPartial.stderr, /missing.*both sides/);
  assert.equal(compare(after, "--definitions", ...strict).stderr, bothPartial.stderr);
  const lenient = compare(after, "--definitions", "--check", "--json");
  assert.equal(lenient.status, 0, lenient.stderr);
  const coverage = JSON.parse(lenient.stdout).coverage;
  assert.equal(coverage.unavailableDefinitions, 0);
  assert.equal(coverage.missingDefinitions, 1);
  assert.match(compare(after, "--definitions").stdout, /Missing on both sides: 1/);
  partial.definitions[0].sql = "  ";
  await writeFile(after, JSON.stringify(partial));
  assert.match(compare(after, ...strict).stderr, /empty definition/);
  const legacy = JSON.parse(await readFile(routines, "utf8"));
  const procedure = legacy.objects.find((object) => object.kind === "procedure");
  procedure.kind = "function";
  await writeFile(after, JSON.stringify(legacy));
  assert.equal(compare(routines, "--check").status, 2);
  const stripped = join(cwd, "legacy-redacted.pgviz.json");
  assert.equal(run("redact", after, "--out", stripped).status, 0);
  const legacyDiff = compare(stripped, "--check", "--json");
  assert.equal(legacyDiff.status, 0, legacyDiff.stderr);
  assert.deepEqual(JSON.parse(legacyDiff.stdout).changes, []);
  await writeFile(after, JSON.stringify({ ...graph, schemas: { include: ["public"], exclude: [] } }));
  const differentScope = compare(simple, "--check");
  assert.equal(differentScope.status, 1);
  assert.equal(differentScope.stdout, "");
  await writeFile(after, "broken snapshot");
  assert.equal(compare(simple, "--check").status, 1);
  const sharedRefs = run(
    "refs",
    "--file",
    sharedFile,
    "--column",
    "ledger.invoices.total",
    "--json",
  );
  assert.equal(sharedRefs.status, 0, sharedRefs.stderr);
  assert.deepEqual(
    JSON.parse(sharedRefs.stdout).paths.map((p) => p.map((h) => h.sourceName)),
    [["ledger.invoice_total(bigint)"], ["ledger.invoice_total(bigint)", "ledger.invoice_summary"]],
  );
  const sameSource = join(cwd, "alias.pgviz.json");
  await link(privateFile, sameSource);
  for (const out of [privateFile, sameSource]) {
    const same = run("redact", privateFile, "--out", out);
    assert.equal(same.status, 1);
    assert.match(same.stderr, /different/);
    assert.equal(await readFile(out, "utf8"), original);
  }
  await writeFile(sameSource, "invalid snapshot");
  assert.equal(run("redact", privateFile, "--out", sharedFile).status, 1);
  assert.equal(await readFile(sharedFile, "utf8"), shared);
  for (const depth of [undefined, "1", "2"]) {
    const result = run(...refArgs, ...(depth ? ["--depth", depth] : []));
    assert.equal(result.status, 0, result.stderr);
    assert.equal(result.stderr, "");
    const refs = JSON.parse(result.stdout);
    assert.equal(refs.database, "simple");
    assert.equal(refs.column.name, "total");
    assert.deepEqual(
      refs.paths.map((path) => path.map((hop) => hop.sourceName)),
      [
        ["ledger.invoice_total(bigint)"],
        ...(depth === "1" ? [] : [["ledger.invoice_total(bigint)", "ledger.invoice_summary"]]),
      ],
    );
  }
  for (const depth of ["0", "3", "1.5"]) {
    const result = run(...refArgs, "--depth", depth);
    assert.equal(result.status, 1, result.stderr);
    assert.match(result.stderr, /--depth must be 1 or 2/);
    assert.equal(result.stdout, "");
  }
  await copyFile(file, join(cwd, "-"));
  const viewers = [
    [["open", file, "--no-browser"], "demo", file],
    [["open", sharedFile, "--no-browser"], "simple", sharedFile],
    [["demo", "--no-browser=true"], "commerce"],
    [["open", "-", "--no-browser"], "demo", file],
  ];
  if (process.platform !== "win32") {
    viewers.push([["open", file], "demo", file, true]);
    viewers.push([["open", file, "--no-browser=false"], "demo", file, true]);
  }
  for (const [args, database, snapshot, opensBrowser] of viewers) {
    server = spawn(executable, args, {
      cwd,
      env,
      stdio: ["ignore", "pipe", "pipe"],
      timeout: 10_000,
    });
    let stderr = "";
    server.stderr.setEncoding("utf8").on("data", (chunk) => {
      stderr += chunk;
    });
    const launcherFailed = opensBrowser
      ? once(server.stderr, "data", { signal: AbortSignal.timeout(3_000) }).catch(() => [])
      : null;
    const closed = once(server, "close");
    const lines = createInterface({ input: server.stdout });
    const [url] = await Promise.race([
      once(lines, "line"),
      closed.then(([code]) => {
        throw Error("viewer exited early: " + code + "\n" + stderr);
      }),
    ]);
    assert.equal(new URL(url).hostname, "127.0.0.1");
    assert.equal(new URL(url).searchParams.get("source"), "cli");
    assert.match(await (await fetch(url)).text(), /<html/i);
    const response = await fetch(new URL("/snapshot.json", url));
    assert.equal(response.status, 200);
    const payload = await response.text();
    assert.equal(JSON.parse(payload).database, database);
    if (snapshot) assert.equal(payload, await readFile(snapshot, "utf8"));
    if (database === "commerce") {
      const body = "ALTER TABLE billing.invoices ALTER COLUMN total TYPE integer;";
      const endpoint = new URL("/review", url);
      const analyze = (origin) => fetch(endpoint, {method: "POST", headers: {origin, "content-type":"application/sql"}, body});
      assert.equal((await analyze("https://example.org")).status, 403);
      const review = await analyze(endpoint.origin);
      assert.equal(review.status, 200);
      assert.equal((await review.json()).changes[0].target.name, "billing.invoices.total");
    }
    for (const [asset, status] of [["main.js", 200], ["style.css", 200], ["/package.json", 404]]) {
      const assetResponse = await fetch(new URL(asset, url));
      assert.equal(assetResponse.status, status);
      await assetResponse.arrayBuffer();
    }
    await launcherFailed;
    server.kill("SIGINT");
    const [code, signal] = await closed;
    server = null;
    if (process.platform !== "win32") {
      assert.equal(signal, null);
      assert.equal(code, 0, stderr);
    }
    assert.equal(stderr, opensBrowser ? "Open the printed URL in your browser.\n" : "");
  }
  console.log("CLI arguments, failed refresh, references, offline viewer, and shutdown passed");
} finally {
  server?.kill("SIGTERM");
  await rm(cwd, { recursive: true, force: true });
}
