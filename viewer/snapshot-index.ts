import type {
  Definition,
  Evidence,
  Relationship,
  Snapshot,
  SnapshotColumn,
  SnapshotObject,
} from "./snapshot";

function append<T>(index: Map<string, T[]>, key: string, value: T) {
  const group = index.get(key);
  if (group) {
    group.push(value);
  } else {
    index.set(key, [value]);
  }
}

export class SnapshotIndex {
  private objects = new Set<string>();
  private owners = new Map<string, string>();
  private incoming = new Map<string, Relationship[]>();
  private outgoing = new Map<string, Relationship[]>();
  private definitions = new Map<string, Definition>();
  private byOwner = new Map<string, Evidence[]>();
  private evidence = new Map<string, Evidence[]>();
  private local = new Map<string, Relationship[]>();
  private keys = new Map<string, Relationship[]>();

  constructor(private snapshot: Snapshot) {
    for (const d of snapshot.definitions) {
      this.definitions.set(d.ownerId, d);
    }
    for (const record of snapshot.evidence) {
      append(this.byOwner, record.ownerId, record);
    }
    for (const o of snapshot.objects) {
      this.objects.add(o.id);
      this.owners.set(o.id, o.parentId ?? o.id);
    }
    for (const c of snapshot.columns) {
      this.owners.set(c.id, c.objectId);
    }
    for (const edge of snapshot.relationships) {
      append(this.incoming, edge.target, edge);
      append(this.outgoing, edge.source, edge);
      const owner = this.owner(edge.source);
      if (this.owner(edge.target) === owner) {
        append(this.local, owner, edge);
      }
      if (edge.kind === "fk") {
        append(this.keys, edge.constraintId!, edge);
      }
    }
    for (const edges of this.keys.values()) {
      edges.sort((a, b) => a.position! - b.position!);
    }
  }

  owner(id: string): string {
    return this.owners.get(id) ?? id;
  }

  definition(owner: string) {
    return this.definitions.get(owner);
  }

  evidenceFor(edge: Relationship): readonly Evidence[] {
    // Validation guarantees that the source owns every occurrence. Only split
    // an owner's records into per-edge lists when its evidence is inspected.
    const records = this.byOwner.get(edge.source);
    if (records) {
      for (const record of records) {
        append(this.evidence, record.relationshipId, record);
      }
      this.byOwner.delete(edge.source);
    }
    return this.evidence.get(edge.id) ?? [];
  }

  localReferences(owner: string): readonly Relationship[] {
    return this.local.get(owner) ?? [];
  }

  foreignKey(constraint: string): readonly Relationship[] {
    return this.keys.get(constraint) ?? [];
  }

  inventory(schema?: string): SnapshotObject[] {
    return this.snapshot.objects.filter((o) => schema === undefined || o.schema === schema);
  }

  findColumn(schema: string, objectName: string, columnName: string): SnapshotColumn | undefined {
    const object = this.snapshot.objects.find(
      (o) =>
        o.schema === schema &&
        o.name === objectName &&
        ["table", "view", "matview", "foreign"].includes(o.kind),
    );
    return this.snapshot.columns.find((c) => c.objectId === object?.id && c.name === columnName);
  }

  objectPairs({ groupNested = true } = {}) {
    const pairs = new Map<
      string,
      { source: string; target: string; relationships: Relationship[] }
    >();
    for (const edge of this.snapshot.relationships) {
      const source =
          !groupNested && this.objects.has(edge.source) ? edge.source : this.owner(edge.source),
        target =
          !groupNested && this.objects.has(edge.target) ? edge.target : this.owner(edge.target);
      if (source === target) {
        continue;
      }
      const key = JSON.stringify([source, target]);
      const pair = pairs.get(key);
      if (pair) {
        pair.relationships.push(edge);
      } else {
        pairs.set(key, { source, target, relationships: [edge] });
      }
    }
    return [...pairs.values()];
  }

  columnReferences(id: string): Relationship[] {
    return [...new Set([...(this.incoming.get(id) ?? []), ...(this.outgoing.get(id) ?? [])])];
  }

  neighborhood(id: string, direction: "incoming" | "outgoing", depth: 1 | 2): Relationship[][] {
    const index = direction === "incoming" ? this.incoming : this.outgoing;
    const next = direction === "incoming" ? "source" : "target";
    const paths: Relationship[][] = [];
    for (const first of index.get(id) ?? []) {
      paths.push([first]);
      if (depth === 2 && first[next] !== id) {
        for (const second of index.get(first[next]) ?? []) {
          if (second[next] !== id && second[next] !== first[next]) {
            paths.push([first, second]);
          }
        }
      }
    }
    return paths;
  }
}
