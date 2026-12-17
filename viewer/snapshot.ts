export type RelKind = "table" | "view" | "matview" | "foreign";

export type EdgeKind =
  | "selects"
  | "reads"
  | "inserts"
  | "updates"
  | "deletes"
  | "writes"
  | "modifies"
  | "calls"
  | "executes"
  | "update-of"
  | "fk"
  | "constrains"
  | "indexes"
  | "default"
  | "depends-on";

export type Provenance = "catalog" | "parsed" | "fallback";

export interface SnapshotObject {
  id: string;
  schema: string;
  name: string;
  kind: RelKind | "function" | "procedure" | "trigger" | "constraint" | "index" | "policy";
  parentId?: string;
  detail?: string;
}

export interface SnapshotColumn {
  id: string;
  objectId: string;
  name: string;
  type: string;
  position: number;
}

export interface Relationship {
  id: string;
  source: string;
  target: string;
  kind: EdgeKind;
  provenance: Provenance;
  constraintId?: string;
  position?: number;
}

export interface Definition {
  ownerId: string;
  sql: string;
}

export interface Evidence {
  id: string;
  relationshipId: string;
  ownerId: string;
  provenance: Provenance;
  snippet: string;
  start?: number;
  end?: number;
}

export interface Snapshot {
  format: "postgres-viz";
  version: 1;
  capturedAt: string;
  database: string;
  databaseIdentity?: string;
  schemas: { include: string[] | null; exclude: string[] };
  objects: SnapshotObject[];
  columns: SnapshotColumn[];
  relationships: Relationship[];
  definitions: Definition[];
  evidence: Evidence[];
  diagnostics: {
    warnings: string[];
    unresolved: {
      ownerId: string;
      identifier: string;
      reason: string;
      snippet: string;
      candidateIds?: string[];
    }[];
  };
}

const kinds = [
  "table",
  "view",
  "matview",
  "foreign",
  "function",
  "procedure",
  "trigger",
  "policy",
  "constraint",
  "index",
];
const relationKinds = ["table", "view", "matview", "foreign"];
const edges = [
  "selects",
  "reads",
  "inserts",
  "updates",
  "deletes",
  "writes",
  "modifies",
  "calls",
  "executes",
  "update-of",
  "fk",
  "constrains",
  "indexes",
  "default",
  "depends-on",
];
const provenance = ["catalog", "fallback", "parsed"];

function assertValid(value: unknown, message: string): asserts value {
  if (!value) {
    throw new Error("Invalid snapshot: " + message);
  }
}

function requireObject(value: unknown, field: string): Record<string, unknown> {
  // JavaScript reports both null and arrays as objects, but snapshot records need named fields.
  const isNonNullObject = value !== null && typeof value === "object";
  const isRecord = isNonNullObject && !Array.isArray(value);
  assertValid(isRecord, field + " must be an object");
  return value as Record<string, unknown>;
}

function requireString(obj: Record<string, unknown>, field: string, allowed?: string[]): string {
  const value = obj[field];
  assertValid(typeof value === "string", "invalid " + field);
  if (allowed) {
    assertValid(allowed.includes(value), "invalid " + field + ": " + value);
  }
  return value;
}

function requireObjectArray(obj: Record<string, unknown>, field: string) {
  const value = obj[field];
  assertValid(Array.isArray(value), field + " must be an array");
  return value.map((item, i) => requireObject(item, field + "[" + i + "]"));
}

function requireStringArray(value: unknown, field: string): asserts value is string[] {
  assertValid(
    Array.isArray(value) && value.every((item) => typeof item === "string"),
    field + " must be a string array",
  );
}

function registerUniqueId(value: string, seen: Set<string>) {
  assertValid(value.length && !seen.has(value), "empty or duplicate ID " + value);
  seen.add(value);
}

function requireKnownId(
  obj: Record<string, unknown>,
  field: string,
  seen: { has(id: string): boolean },
) {
  const id = requireString(obj, field);
  assertValid(seen.has(id), field + " references unknown ID " + id);
  return id;
}

function isValidPosition(value: unknown): value is number {
  // Column and foreign key positions count from one.
  const isInteger = typeof value === "number" && Number.isSafeInteger(value);
  return isInteger && value > 0;
}

function isValidCaptureTimestamp(value: string): boolean {
  const timestamp =
    /^\d{4}-\d{2}-\d{2}T(?:[01]\d|2[0-3]):[0-5]\d:[0-5]\d(?:\.\d+)?(?:Z|[+-](?:[01]\d|2[0-3]):[0-5]\d)$/;
  if (!timestamp.test(value)) {
    return false;
  }
  const date = value.slice(0, 10);
  const parsed = new Date(date);
  return Number.isFinite(parsed.getTime()) && parsed.toISOString().slice(0, 10) === date;
}

export function readSnapshot(value: unknown): Snapshot {
  const root = requireObject(value, "snapshot");
  if (root.graph && !root.format) {
    throw new Error(
      "Legacy graph-only export lacks SQL evidence, analysis diagnostics and constraint mappings. Scan the database again to create a v1 snapshot.",
    );
  }

  assertValid(root.format === "postgres-viz", "expected postgres-viz format");
  assertValid(typeof root.version === "number", "version must be a number");
  assertValid(root.version === 1, "unsupported version " + root.version + " (supported: 1)");
  requireString(root, "database");
  if (root.databaseIdentity !== undefined) {
    assertValid(
      /^[0-9a-f]{64}$/.test(requireString(root, "databaseIdentity")),
      "invalid databaseIdentity",
    );
  }
  assertValid(isValidCaptureTimestamp(requireString(root, "capturedAt")), "invalid capturedAt");

  const schemas = requireObject(root.schemas, "schemas");
  if (schemas.include !== null) {
    requireStringArray(schemas.include, "schemas.include");
  }
  requireStringArray(schemas.exclude, "schemas.exclude");

  const ids = new Set<string>();
  const objects = new Map<string, string>();
  const parents = new Map<string, string>();
  const objectRows = requireObjectArray(root, "objects");

  for (const o of objectRows) {
    const id = requireString(o, "id");
    registerUniqueId(id, ids);
    objects.set(id, requireString(o, "kind", kinds));
    requireString(o, "schema");
    requireString(o, "name");
    if (o.detail !== undefined) {
      requireString(o, "detail");
    }
  }

  for (const o of objectRows) {
    if (o.parentId !== undefined) {
      const parent = requireKnownId(o, "parentId", objects);
      parents.set(String(o.id), parent);
      assertValid(
        relationKinds.includes(objects.get(parent)!) &&
          ["constraint", "index", "trigger", "policy"].includes(String(o.kind)),
        "invalid object parent " + parent,
      );
    }
  }

  const columns = new Map<string, string>();
  const positions = new Map<string, Set<number>>();
  for (const c of requireObjectArray(root, "columns")) {
    const id = requireString(c, "id");
    registerUniqueId(id, ids);
    const owner = requireKnownId(c, "objectId", objects);
    assertValid(
      relationKinds.includes(objects.get(owner)!),
      "column owner must be a relation: " + owner,
    );
    columns.set(id, owner);
    requireString(c, "type");
    requireString(c, "name");
    assertValid(isValidPosition(c.position), "invalid column position");

    let seen = positions.get(owner);
    if (!seen) {
      positions.set(owner, (seen = new Set()));
    }
    assertValid(!seen.has(c.position), "duplicate column position " + c.position + " on " + owner);
    seen.add(c.position);
  }

  const endpoints = new Set(ids);
  const relationships = new Map<string, string>();
  const fks = new Map<string, { target: string; positions: Set<number> }>();
  for (const r of requireObjectArray(root, "relationships")) {
    const id = requireString(r, "id");
    registerUniqueId(id, ids);
    const sourceId = requireKnownId(r, "source", endpoints);
    const targetId = requireKnownId(r, "target", endpoints);
    relationships.set(id, sourceId);
    requireString(r, "kind", edges);
    requireString(r, "provenance", provenance);
    if (r.constraintId !== undefined) {
      requireString(r, "constraintId");
    }
    if (r.position !== undefined) {
      assertValid(Number.isSafeInteger(r.position), "invalid relationship position");
    }

    if (r.kind === "fk") {
      const constraint = requireKnownId(r, "constraintId", objects);
      assertValid(objects.get(constraint) === "constraint", "invalid FK constraint");
      // Each edge represents one column pair. Its position preserves the order of a composite key.
      const { position } = r;
      const hasPosition = isValidPosition(position);
      const connectsColumns = columns.has(sourceId) && columns.has(targetId);
      assertValid(hasPosition && connectsColumns, "FK requires ordered column endpoints");
      const target = columns.get(targetId)!;
      assertValid(
        parents.get(constraint) === columns.get(sourceId),
        "FK source and constraint have different owners",
      );
      const group = fks.get(constraint) ?? { target, positions: new Set<number>() };
      assertValid(
        group.target === target && !group.positions.has(position),
        "invalid FK target or repeated position on " + constraint,
      );
      group.positions.add(position);
      fks.set(constraint, group);
    }
  }

  for (const [id, group] of fks) {
    for (const ordinal of group.positions) {
      assertValid(ordinal <= group.positions.size, "missing FK position on " + id);
    }
  }

  const definitions = new Map<string, string>();
  for (const d of requireObjectArray(root, "definitions")) {
    const owner = requireKnownId(d, "ownerId", objects);
    assertValid(!definitions.has(owner), "duplicate definition for " + owner);
    definitions.set(owner, requireString(d, "sql"));
  }

  for (const e of requireObjectArray(root, "evidence")) {
    registerUniqueId(requireString(e, "id"), ids);
    const owner = requireKnownId(e, "ownerId", definitions);
    const relationship = requireKnownId(e, "relationshipId", relationships);
    assertValid(
      owner === relationships.get(relationship),
      "evidence owner does not match relationship source",
    );
    requireString(e, "snippet");
    requireString(e, "provenance", provenance);

    const { start, end } = e;
    if (start !== undefined || end !== undefined) {
      // A highlight needs both offsets. Slicing alone would silently clamp out-of-bounds values.
      const hasStart = typeof start === "number" && Number.isSafeInteger(start);
      const hasEnd = typeof end === "number" && Number.isSafeInteger(end);
      assertValid(hasStart && hasEnd, "invalid evidence range");

      const withinDefinition = start >= 0 && end <= definitions.get(owner)!.length;
      const inOrder = start <= end;
      assertValid(withinDefinition && inOrder, "invalid evidence range");
    }
  }

  const diagnostics = requireObject(root.diagnostics, "diagnostics");
  requireStringArray(diagnostics.warnings, "diagnostics.warnings");
  for (const d of requireObjectArray(diagnostics, "unresolved")) {
    requireKnownId(d, "ownerId", objects);
    requireString(d, "reason");
    requireString(d, "identifier");
    requireString(d, "snippet");
    if (d.candidateIds !== undefined) {
      requireStringArray(d.candidateIds, "candidateIds");
      for (const id of d.candidateIds) {
        assertValid(endpoints.has(id), "diagnostic references unknown candidate " + id);
      }
    }
  }

  const snapshot = value as Snapshot;
  // Early v1 captures labeled procedures as functions. PostgreSQL's captured
  // CREATE statement distinguishes them even when the original DB is offline.
  const procedures = new Set<string>();
  for (const [id, sql] of definitions) {
    if (
      objects.get(id) === "function" &&
      /^\s*CREATE\s+(?:OR\s+REPLACE\s+)?PROCEDURE\s/i.test(sql)
    ) {
      procedures.add(id);
    }
  }

  if (!procedures.size) {
    return snapshot;
  }
  return {
    ...snapshot,
    objects: snapshot.objects.map((o) => (procedures.has(o.id) ? { ...o, kind: "procedure" } : o)),
  };
}
