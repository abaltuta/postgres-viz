import type {
  Definition,
  Evidence,
  Relationship,
  Snapshot,
  SnapshotColumn,
  SnapshotObject,
} from "./snapshot";

export function append<T>(index: Map<string, T[]>, key: string, value: T) {
  const group = index.get(key);
  if (group) {
    group.push(value);
  } else {
    index.set(key, [value]);
  }
}

export type Pair = { source: string; target: string; relationships: Relationship[] };

export class SnapshotIndex {
  readonly objectPairs: readonly Pair[];
  readonly objects: ReadonlyMap<string, SnapshotObject>;
  readonly objectsBySchema: ReadonlyMap<string, SnapshotObject[]>;
  readonly objectKinds: ReadonlySet<SnapshotObject["kind"]>;
  readonly columns: ReadonlyMap<string, SnapshotColumn>;
  readonly columnsByObject: ReadonlyMap<string, SnapshotColumn[]>;
  readonly columnNames: ReadonlySet<string>;
  private incoming = new Map<string, Relationship[]>();
  private outgoing = new Map<string, Relationship[]>();
  private definitions = new Map<string, Definition>();
  private byOwner = new Map<string, Evidence[]>();
  private evidence = new Map<string, Evidence[]>();
  private local = new Map<string, Relationship[]>();
  private keys = new Map<string, Relationship[]>();

  constructor(snapshot: Snapshot) {
    for (const d of snapshot.definitions) {
      this.definitions.set(d.ownerId, d);
    }
    for (const record of snapshot.evidence) {
      append(this.byOwner, record.ownerId, record);
    }
    const objects = new Map<string, SnapshotObject>();
    const objectsBySchema = new Map<string, SnapshotObject[]>();
    const objectKinds = new Set<SnapshotObject["kind"]>();
    for (const o of snapshot.objects) {
      objects.set(o.id, o);
      append(objectsBySchema, o.schema, o);
      objectKinds.add(o.kind);
    }
    this.objects = objects;
    this.objectsBySchema = objectsBySchema;
    this.objectKinds = objectKinds;
    const columns = new Map<string, SnapshotColumn>();
    const columnsByObject = new Map<string, SnapshotColumn[]>();
    const columnNames = new Set<string>();
    for (const c of snapshot.columns) {
      columns.set(c.id, c);
      append(columnsByObject, c.objectId, c);
      columnNames.add(c.name);
    }
    for (const group of columnsByObject.values()) {
      group.sort((a, b) => a.position - b.position);
    }
    this.columns = columns;
    this.columnsByObject = columnsByObject;
    this.columnNames = columnNames;
    const object = (id: string) => columns.get(id)?.objectId ?? id;
    const pairs: Pair[] = [];
    const bySource = new Map<string, Map<string, Relationship[]>>();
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
      const source = object(edge.source);
      const target = object(edge.target);
      if (source !== target) {
        let targets = bySource.get(source);
        if (!targets) {
          bySource.set(source, (targets = new Map()));
        }
        let relationships = targets.get(target);
        if (!relationships) {
          targets.set(target, (relationships = []));
          pairs.push({ source, target, relationships });
        }
        relationships.push(edge);
      }
    }
    this.objectPairs = pairs;
    for (const edges of this.keys.values()) {
      edges.sort((a, b) => a.position! - b.position!);
    }
  }

  // PostgreSQL can reuse an ID after an object or its parent is replaced.
  sameEndpoint(previous: SnapshotIndex, id: string): boolean {
    const oldColumn = previous.columns.get(id);
    if (oldColumn) {
      const current = this.columns.get(id);
      return (
        current?.name === oldColumn.name &&
        current.objectId === oldColumn.objectId &&
        this.sameEndpoint(previous, current.objectId)
      );
    }

    const oldObject = previous.objects.get(id);
    const current = this.objects.get(id);
    return (
      !!oldObject &&
      !!current &&
      oldObject.kind === current.kind &&
      oldObject.name === current.name &&
      oldObject.schema === current.schema &&
      oldObject.parentId === current.parentId &&
      (!current.parentId || this.sameEndpoint(previous, current.parentId))
    );
  }

  owner(id: string): string {
    return this.columns.get(id)?.objectId ?? this.objects.get(id)?.parentId ?? id;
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

  adjacent(id: string, incoming: boolean): readonly Relationship[] {
    return (incoming ? this.incoming : this.outgoing).get(id) ?? [];
  }

  columnReferences(id: string): Relationship[] {
    const references = new Set(this.incoming.get(id));
    for (const edge of this.outgoing.get(id) ?? []) {
      references.add(edge);
    }
    return [...references];
  }

  neighborhood(
    id: string,
    direction: "incoming" | "outgoing",
    depth: 1 | 2,
    include?: (edge: Relationship) => boolean,
  ): Relationship[][] {
    const index = direction === "incoming" ? this.incoming : this.outgoing;
    const next = direction === "incoming" ? "source" : "target";
    const paths: Relationship[][] = [];
    for (const first of index.get(id) ?? []) {
      if (include && !include(first)) {
        continue;
      }
      paths.push([first]);
      if (depth === 2 && first[next] !== id) {
        for (const second of index.get(first[next]) ?? []) {
          if (
            second[next] !== id &&
            second[next] !== first[next] &&
            (!include || include(second))
          ) {
            paths.push([first, second]);
          }
        }
      }
    }
    return paths;
  }
}
