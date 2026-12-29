import assert from "node:assert/strict";
import { readSnapshot } from "../viewer/snapshot";
import quotedInvoices from "./fixtures/quoted-invoices.pgviz.json";
import readerCases from "./fixtures/snapshot-reader-cases.json";
import { SnapshotIndex } from "../viewer/snapshot-index";

const fixture = readSnapshot(quotedInvoices);
for (const tc of readerCases) {
  const input = structuredClone(fixture);
  input.diagnostics.unresolved = [
    { ownerId: "f", identifier: "x", reason: "unknown", snippet: "x" },
  ];
  const parts = tc.path.split(".");
  const key = parts.pop()!;
  let parent = input as unknown as Record<string, unknown>;
  for (const part of parts) {
    parent = parent[part] as Record<string, unknown>;
  }
  if ("value" in tc) {
    parent[key] = tc.value;
  } else {
    if (tc.rename) {
      parent[tc.rename] = parent[key];
    }
    delete parent[key];
  }
  if (tc.valid) {
    assert.doesNotThrow(() => readSnapshot(input), tc.path);
  } else {
    assert.throws(() => readSnapshot(input), /invalid snapshot/i, tc.path);
  }
}
const routine = structuredClone(fixture);
routine.definitions.find((d) => d.ownerId === "f")!.sql =
  "CREATE OR REPLACE PROCEDURE billing.adjust() LANGUAGE sql AS $$SELECT 1$$";
assert.equal(readSnapshot(routine).objects.find((o) => o.id === "f")?.kind, "function");
routine.objects.find((o) => o.id === "f")!.kind = "procedure";
assert.equal(readSnapshot(routine).objects.find((o) => o.id === "f")?.kind, "procedure");
assert.deepEqual(readSnapshot(JSON.parse(JSON.stringify(fixture))), fixture);
assert.throws(() => readSnapshot({ ...fixture, version: 2 }), /version.*2/i);
assert.throws(() => readSnapshot({ graph: { nodes: [], edges: [] } }), /legacy.*evidence/i);
assert.throws(() => readSnapshot({ ...fixture, columns: [] }), /target.*a/i);
const invalidEndpoint = structuredClone(fixture);
invalidEndpoint.relationships[1]!.target = "reads";
assert.throws(() => readSnapshot(invalidEndpoint), /target.*reads/i);
const candidates = structuredClone(fixture);
candidates.diagnostics.unresolved.push({
  ownerId: "f",
  identifier: "x",
  reason: "unknown",
  snippet: "x",
  candidateIds: ["a", "t", "e"],
});
assert.throws(() => readSnapshot(candidates), /unknown candidate e$/i);
assert.throws(
  () =>
    readSnapshot({ ...fixture, columns: fixture.columns.map((c) => ({ ...c, objectId: "f" })) }),
  /column.*relation/i,
);
assert.throws(
  () => readSnapshot({ ...fixture, columns: fixture.columns.map((c) => ({ ...c, position: 1 })) }),
  /duplicate column position/i,
);
assert.throws(
  () =>
    readSnapshot({
      ...fixture,
      relationships: fixture.relationships.map((r) =>
        r.kind === "fk" ? { ...r, position: 2 } : r,
      ),
    }),
  /FK.*position/i,
);
const index = new SnapshotIndex(fixture);
const reordered = new SnapshotIndex({ ...fixture, columns: [...fixture.columns].reverse() });
assert.deepEqual(reordered.columnsByObject.get("t"), fixture.columns);
const reduced = new SnapshotIndex({ ...fixture, columns: fixture.columns.slice(0, 1) });
assert.equal(reordered.sameEndpoint(index, "a"), true);
assert.equal(reduced.sameEndpoint(index, "b"), false);
const renamed = new SnapshotIndex({
  ...fixture,
  objects: fixture.objects.map((o) => (o.id === "t" ? { ...o, name: "replacement" } : o)),
});
assert.equal(renamed.sameEndpoint(index, "a"), false);
assert.equal(renamed.sameEndpoint(index, "k"), false);
assert.equal(renamed.sameEndpoint(index, "f"), true);
assert.deepEqual([...reduced.columnNames], ["amount"]);
assert.equal(index.columnNames.has("memo"), true);
const repeated = { ...fixture.evidence[0]!, id: "repeat" };
const occurrences = new SnapshotIndex({
  ...fixture,
  evidence: [...fixture.evidence, repeated],
});
const reads = fixture.relationships.find((r) => r.id === "reads")!;
assert.deepEqual(occurrences.evidenceFor({ ...reads, id: "absent" }), []);
assert.deepEqual(occurrences.evidenceFor(reads), [fixture.evidence[0], repeated]);
assert.deepEqual(occurrences.evidenceFor(reads), [fixture.evidence[0], repeated]);
assert.deepEqual(index.evidenceFor(reads), [fixture.evidence[0]]);
assert.equal(
  index.definition("f"),
  fixture.definitions.find((d) => d.ownerId === "f"),
);
const dependency = readSnapshot({
  ...fixture,
  relationships: [
    ...fixture.relationships,
    { id: "dependency", source: "f", target: "a", kind: "depends-on", provenance: "catalog" },
  ],
});
assert.equal(dependency.relationships.at(-1)?.kind, "depends-on");
const policy = readSnapshot({
  ...fixture,
  objects: [
    ...fixture.objects,
    { id: "policy", parentId: "t", name: "guard", schema: "billing", kind: "policy" },
  ],
  relationships: [
    ...fixture.relationships,
    { id: "policy-read", source: "policy", target: "a", kind: "reads", provenance: "catalog" },
    { id: "policy-call", source: "policy", target: "f", kind: "calls", provenance: "catalog" },
    { id: "more-reads", source: "f", target: "b", kind: "reads", provenance: "catalog" },
  ],
});
const policyIndex = new SnapshotIndex(policy);
assert.equal(policyIndex.columns.get("a"), policy.columns[0]);
assert.equal(policyIndex.owner("a"), "t");
assert.equal(policyIndex.owner("unknown"), "unknown");
assert.equal(policyIndex.objects.get("policy"), policy.objects.at(-1));
assert.equal(policyIndex.owner("policy"), "t");
assert(!policyIndex.objects.has("a"));
assert.deepEqual(
  policyIndex.localReferences("t").map((edge) => edge.id),
  ["fk", "policy-read"],
);
assert.deepEqual(
  policyIndex.foreignKey("k").map((edge) => edge.id),
  ["fk"],
);
assert.deepEqual(policyIndex.foreignKey("policy"), []);
assert(policyIndex.columnReferences("a").some((edge) => edge.id === "policy-read"));
assert(policyIndex.neighborhood("f", "incoming", 1).some(([edge]) => edge?.id === "policy-call"));
// The function reads a column of t. Only grouped routes show it as a hit on t.
assert.deepEqual(index.neighborhood("t", "incoming", 1), []);
assert.deepEqual(
  index.objectPairs.filter((pair) => pair.target === "t").map((pair) => pair.source),
  ["f"],
);
assert.deepEqual(
  index.neighborhood("a", "incoming", 2).map((path) => path.map((edge) => edge.id)),
  [["reads"], ["reads", "calls"]],
);
assert.deepEqual(index.neighborhood("b", "incoming", 2), []);
assert.deepEqual(
  index.neighborhood("a", "incoming", 2, (edge) => edge.id !== "reads"),
  [],
);
assert.deepEqual(
  index.neighborhood("a", "incoming", 2, (edge) => edge.id !== "calls"),
  index.neighborhood("a", "incoming", 1),
);
assert.deepEqual(
  policyIndex.objectPairs.map(({ source, target, relationships }) => [
    source,
    target,
    relationships.map((edge) => edge.id),
  ]),
  [
    ["f", "t", ["reads", "more-reads"]],
    ["v", "f", ["calls"]],
    ["policy", "t", ["policy-read"]],
    ["policy", "f", ["policy-call"]],
  ],
);
assert.deepEqual(
  index.columnReferences("previous").map((edge) => edge.constraintId),
  ["k"],
);
console.log("snapshot compatibility and offline queries passed");
