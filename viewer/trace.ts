import { el, button } from "./dom";
import { strictUtf8, type Snapshot, type Relationship } from "./snapshot";
import { append, type Pair, type SnapshotIndex } from "./snapshot-index";

export type Settings = {
  incoming: boolean;
  depth: number;
  exact: boolean;
  pin?: { path: string[]; step: number };
};
type Parents = Map<string, Map<string, Relationship[]>>;

function relationshipKinds(groups: Iterable<Relationship[]>) {
  const kinds = new Set<string>();
  for (const edges of groups) {
    for (const edge of edges) {
      kinds.add(edge.kind);
    }
  }
  return [...kinds].join(", ");
}

function graph(data: Snapshot, index: SnapshotIndex, root: string, settings: Settings) {
  const { incoming, exact, depth } = settings;
  const layers = [[root]];
  const parents: Parents = new Map([[root, new Map()]]);
  const distance = new Map([[root, 0]]);
  for (let hop = 1; hop <= depth; hop++) {
    const next: string[] = [];
    const layer = layers[hop - 1]!;
    let edges: readonly (Relationship | Pair)[] = index.objectPairs;
    if (exact || (hop === 1 && index.columns.has(root))) {
      // Multiple endpoints need snapshot order to preserve the default route.
      edges = layer.length === 1 ? index.adjacent(layer[0]!, incoming) : data.relationships;
    }
    for (const edge of edges) {
      const a = incoming ? edge.target : edge.source;
      if (distance.get(a) !== hop - 1) {
        continue;
      }
      const to = incoming ? edge.source : edge.target;
      const b = exact ? to : (index.columns.get(to)?.objectId ?? to);
      if (!distance.has(b)) {
        distance.set(b, hop);
        next.push(b);
        parents.set(b, new Map());
      }
      if (distance.get(b) === hop) {
        const via = parents.get(b)!;
        if ("kind" in edge) {
          append(via, a, edge);
        } else {
          via.set(a, edge.relationships);
        }
      }
    }
    if (!next.length) {
      break;
    }
    layers.push(next);
  }
  return { layers, parents };
}

export function traceView(
  host: Element,
  data: Snapshot,
  index: SnapshotIndex,
  root: string,
  routes: boolean,
  settings: Settings,
  actions: {
    label: (id: string) => string;
    go: (id: string) => void;
    search: () => void;
    inspect: (host: HTMLElement, edges: Relationship[]) => void;
    clearInspection: () => void;
    redraw: () => void;
  },
) {
  const { label, go, search, inspect, clearInspection, redraw } = actions;
  const { layers, parents } = graph(data, index, root, settings);
  const panel = el(host, "section", undefined, "trace-panel");
  const reverse = () => {
    settings.incoming = !settings.incoming;
    settings.pin = undefined;
    redraw();
  };
  const heading = el(panel, "div", undefined, "tools");
  el(heading, "h2", label(root), "mono");
  button(heading, "Change object", search);
  const tools = el(panel, "div", undefined, "tools");
  for (const incoming of [true, false]) {
    button(
      tools,
      incoming ? "Who uses this?" : "What does it need?",
      () => {
        if (settings.incoming !== incoming) {
          reverse();
        }
      },
      undefined,
      settings.incoming === incoming,
    );
  }
  const depth = el(tools, "select");
  depth.setAttribute("aria-label", "Hop depth");
  for (let i = 1; i <= 6; i++) {
    depth.add(
      new Option(i + " hop" + (i === 1 ? "" : "s"), String(i), false, i === settings.depth),
    );
  }
  depth.onchange = () => {
    settings.depth = Number(depth.value);
    redraw();
  };
  const scope = el(tools, "select");
  scope.setAttribute("aria-label", "Endpoint grouping");
  scope.add(new Option("Group by object", "grouped"));
  scope.add(new Option("Exact endpoints", "exact", false, settings.exact));
  scope.onchange = () => {
    settings.exact = scope.value === "exact";
    redraw();
  };
  const intro = settings.exact
    ? "Columns stay separate."
    : index.columns.has(root)
      ? "Start from this column only. Group reached columns by object."
      : "Columns are grouped by object.";
  el(
    panel,
    "p",
    parents.size -
      1 +
      " reached · " +
      intro +
      (settings.incoming
        ? " Follow the arrows to see who uses this."
        : " Follow the arrows to see dependencies."),
    "muted",
  );
  const board = el(panel, "div", undefined, routes ? "routes" : "trace-map pan");
  const detail = el(panel, "section", undefined, "trace-detail");
  const buttons = new Map<string, HTMLButtonElement>();
  const lines: [SVGPathElement, string, string][] = [];
  function pick(id: string) {
    const path = [id];
    while (path[0] !== root) {
      path.unshift(parents.get(path[0]!)!.keys().next().value!);
    }
    pin(path, path.length - 1);
  }

  // For each ancestor, remember one shortest step toward the destination.
  function stepsTo(id: string) {
    const next = new Map([[id, id]]);
    for (const node of next.keys()) {
      for (const parent of parents.get(node)!.keys()) {
        if (!next.has(parent)) {
          next.set(parent, node);
        }
      }
    }
    return next;
  }

  function pin(path: string[], step: number) {
    const selected = path.at(-1)!;
    for (const [key, b] of buttons) {
      b.setAttribute("aria-pressed", String(path.includes(key)));
      b.classList.toggle("off-route", path.length > 1 && !path.includes(key));
    }
    for (const [line, a, b] of lines) {
      line.classList.toggle("off-route", path.length > 1 && path[path.indexOf(b) - 1] !== a);
    }
    detail.replaceChildren();
    const header = el(detail, "div", undefined, "tools");
    if (path.length === 1) {
      clearInspection();
      settings.pin = { path, step };
      const sql = index.definition(index.columns.get(root)?.objectId ?? root)?.sql;
      if (sql) {
        el(detail, "pre", sql, "object-detail");
      } else {
        el(header, "span", "Select a destination to pin a route.", "muted");
      }
      return;
    }
    const hops = path.slice(1).map((id, i) => parents.get(id)!.get(path[i]!)!);
    el(
      header,
      "h2",
      hops.length + (hops.length === 1 ? " hop to " : " hops to ") + label(selected),
    );
    button(header, "View trace JSON", () => {
      const endpoint = (id: string) => ({
        id,
        name: label(id),
        kind: index.objects.get(id)?.kind ?? "column",
      });
      const trace = {
        database: data.database,
        capturedAt: data.capturedAt,
        direction: settings.incoming ? "incoming" : "outgoing",
        grouping: settings.exact ? "exact" : index.columns.has(root) ? "column-first" : "object",
        route: path.map(endpoint),
        hops: hops.map((edges, i) => ({
          hop: i + 1,
          relationships: edges.map((r) => ({
            ...r,
            sourceName: label(r.source),
            targetName: label(r.target),
            evidence: index.evidenceFor(r),
          })),
        })),
      };
      const dialog = el(detail, "dialog", undefined, "palette trace-json");
      el(dialog, "h2", hops.length === 1 ? "Direct relationships only" : "Selected route only");
      el(dialog, "p", "Includes captured SQL evidence. Review before sharing.", "muted");
      const text = el(dialog, "textarea");
      text.readOnly = true;
      text.setAttribute("aria-label", "Trace JSON");
      text.value = JSON.stringify(trace, null, 2);
      const actions = el(dialog, "div", undefined, "tools");
      const copy = button(actions, "Copy JSON", async () => {
        try {
          await navigator.clipboard.writeText(text.value);
          copy.textContent = "Copied";
        } catch {
          text.select();
          copy.textContent = "Selected · use Ctrl/Cmd+C";
        }
      });
      button(actions, "Close", () => dialog.close());
      dialog.onclose = () => dialog.remove();
      dialog.showModal();
    });
    button(header, "Clear route", () => pick(root));
    const grid = el(detail, "div", undefined, "inspection");
    const rail = el(grid, "div", undefined, "route-steps list");
    const proof = el(grid, "div");
    function show(i: number) {
      settings.pin = { path, step: i };
      const key = path[i]!;
      const via = parents.get(key)!;
      for (const [j, control] of controls.entries()) {
        control.setAttribute("aria-pressed", String(j + 1 === i));
      }
      proof.replaceChildren();
      const tools = el(proof, "div", undefined, "tools");
      el(tools, "h3", "Hop " + i + " · " + label(key));
      if (via.size > 1) {
        const s = el(tools, "select");
        s.setAttribute("aria-label", "Route via");
        for (const a of via.keys()) {
          s.add(new Option("via " + label(a), a, false, a === path[i - 1]));
        }
        s.onchange = () => {
          const next = stepsTo(s.value);
          const prefix = path.slice(0, i);
          while (!next.has(prefix.at(-1)!)) {
            prefix.pop();
          }
          while (prefix.at(-1) !== s.value) {
            prefix.push(next.get(prefix.at(-1)!)!);
          }
          pin(prefix.concat(path.slice(i)), i);
        };
      }
      button(tools, "Start from " + label(key), () => go(key));
      inspect(proof, hops[i - 1]!);
    }
    const controls = hops.map((edges, j) => {
      const b = button(rail, "", () => show(j + 1), "entry");
      el(b, "small", "Hop " + (j + 1) + " · " + relationshipKinds([edges]));
      el(b, "strong", label(path[j + 1]!));
      return b;
    });
    show(step);
  }
  function node(p: Element, id: string) {
    const b = button(
      p,
      "",
      () => {
        const current = settings.pin?.path;
        if (current && current.indexOf(id) > 0) {
          pin(current, current.indexOf(id));
        } else {
          pick(id);
        }
      },
      "trace-node",
      false,
    );
    b.title = label(id);
    buttons.set(id, b);
    const col = index.columns.get(id);
    const o = index.objects.get(col?.objectId ?? id)!;
    el(b, "small", o.schema + " / " + (col ? "column" : o.kind));
    el(b, "strong", col ? o.name + "." + col.name : o.name);
    el(b, "small", id === root ? "Starting point" : relationshipKinds(parents.get(id)!.values()));
    return b;
  }
  if (layers.length === 1) {
    el(board, "p", "No recorded paths in this direction.");
    button(board, "Reverse direction", reverse);
  } else if (routes) {
    for (const [i, ids] of layers.entries()) {
      if (!i) {
        continue;
      }
      const row = el(board, "div", undefined, "tools");
      el(row, "strong", "Hop " + i + " · " + ids.length);
      for (const id of ids) {
        node(row, id);
      }
    }
  } else {
    const canvas = el(board, "div", undefined, "trace-canvas");
    const h = Math.max(...layers.map((l) => l.length)) * 116;
    canvas.style.width = layers.length * 270 + "px";
    canvas.style.height = h + 42 + "px";
    const ns = "http://www.w3.org/2000/svg";
    const svg = document.createElementNS(ns, "svg");
    canvas.append(svg);
    const positions = new Map<string, [number, number]>();
    function highlight(id: string) {
      const seen = stepsTo(id);
      for (const [k, b] of buttons) {
        b.classList.toggle("dim", id !== root && !seen.has(k));
      }
      for (const [line, , k] of lines) {
        line.classList.toggle("dim", id !== root && !seen.has(k));
      }
    }
    layers.forEach((ids, i) => {
      const x = 18 + i * 270;
      const title = el(canvas, "strong", i ? "Hop " + i + " · " + ids.length : "Start");
      title.style.left = x + "px";
      ids.forEach((id, j) => {
        const y = 36 + (h / ids.length) * (j + 0.5);
        const b = node(canvas, id);
        b.style.left = x + "px";
        b.style.top = y - 46 + "px";
        b.onfocus = b.onmouseenter = () => highlight(id);
        b.onblur = b.onmouseleave = () => highlight(root);
        positions.set(id, [x, y]);
        for (const prev of parents.get(id)!.keys()) {
          const [px, py] = positions.get(prev)!;
          const line = document.createElementNS(ns, "path");
          line.setAttribute(
            "d",
            `M${px + 220} ${py} C${x - 25} ${py} ${x - 25} ${y} ${x} ${y} m-7 -4 l6 4 -6 4`,
          );
          svg.append(line);
          lines.push([line, prev, id]);
        }
      });
    });
  }
  const saved = settings.pin;
  if (
    saved &&
    saved.path[0] === root &&
    saved.path.every((id, i) => !i || parents.get(id)?.has(saved.path[i - 1]!))
  ) {
    pin(saved.path, saved.step);
  } else {
    pick(layers.at(-1)![0]!);
    // Let the preview follow the hop limit until the user picks a node or hop.
    settings.pin = undefined;
  }
}

type Endpoint = { id: string; name: string; kind: string };
type Affected = Endpoint & {
  viaId: string;
  depth: number;
  reason: string;
  possible: boolean;
  effect: string;
  relationship: Relationship & { targetName: string };
};
type Action = { statement: number; action: number };
interface Report {
  scope: string;
  partial: boolean;
  issues: (Partial<Action> & { message: string })[];
  changes: (Action & {
    target: Endpoint;
    operation: string;
    before?: string;
    after?: string;
    affected: Affected[];
  })[];
}
export interface ReviewState {
  sql: string;
  available: boolean;
  report?: Report;
}

export function migrationReview(
  host: Element,
  state: ReviewState,
  commerce: boolean,
  go: (id: string) => void,
) {
  const panel = el(host, "section", undefined, "trace-panel");
  el(panel, "h2", "Migration review");
  if (!state.available) {
    el(
      panel,
      "p",
      "Open this snapshot with the local CLI to review migration SQL. This keeps parsing inside the PostgreSQL worker.",
    );
    el(panel, "pre", "postgres-viz open snapshot.pgviz.json");
    return;
  }
  el(
    panel,
    "p",
    "Paste a migration to find existing consumers. SQL stays on this machine and is never executed.",
    "muted",
  );
  const input = el(panel, "textarea");
  input.setAttribute("aria-label", "Migration SQL");
  input.spellcheck = false;
  input.placeholder = "ALTER TABLE schema_name.table_name ALTER COLUMN column_name TYPE integer;";
  input.value = state.sql;
  const actions = el(panel, "div", undefined, "tools");
  const result = el(panel, "div");
  function location({ statement, action }: Partial<Action>) {
    return statement ? `Statement ${statement}, action ${action} · ` : "";
  }
  function show(report: Report) {
    result.replaceChildren();
    el(result, "p", report.scope, "muted");
    if (report.partial) {
      el(result, "strong", "Partial review · Some dependencies or actions could not be resolved.");
    }
    for (const issue of report.issues) {
      el(result, "p", location(issue) + issue.message);
    }
    for (const c of report.changes) {
      const group = el(result, "section", undefined, "change");
      el(group, "small", location(c) + c.operation.replaceAll("_", " "));
      const row = el(group, "div", undefined, "tools");
      el(row, "h3", c.target.name + (c.after ? " · " + c.before + " → " + c.after : ""));
      button(row, "Trace users", () => go(c.target.id));
      if (!c.affected.length) {
        el(group, "p", "No recorded dependents. This does not establish safety.");
        continue;
      }
      const lookup = new Map(c.affected.map((a) => [a.id, a]));
      const direct = c.affected.filter((a) => a.depth === 1).length;
      el(
        group,
        "p",
        direct +
          " direct · " +
          (c.affected.length - direct) +
          " downstream · Expand an item to see its recorded path.",
      );
      const list = el(group, "div", undefined, "review-list");
      for (const item of c.affected) {
        const d = el(list, "details");
        const summary = el(d, "summary");
        el(
          summary,
          "small",
          "Hop " + item.depth + " · " + item.kind + (item.possible ? " · possible" : ""),
        );
        el(summary, "strong", item.name);
        const note = el(summary, "span");
        if (item.effect === "potential_blocker") {
          el(note, "b", "Potential blocker · ");
        }
        note.append(item.reason);
        d.ontoggle = () => {
          if (!d.open || d.childElementCount > 1) {
            return;
          }
          const path = [item];
          while (path.at(-1)!.viaId !== c.target.id) {
            path.push(lookup.get(path.at(-1)!.viaId)!);
          }
          const trail = el(d, "div", undefined, "tools");
          button(trail, c.target.name, () => go(c.target.id));
          for (const step of path.reverse()) {
            el(
              trail,
              "small",
              "← " + step.relationship.kind + " · " + step.relationship.provenance,
            );
            button(trail, step.name, () => go(step.id));
            if (step.viaId !== step.relationship.target) {
              el(
                d,
                "p",
                step.name +
                  " " +
                  step.relationship.kind +
                  " " +
                  step.relationship.targetName +
                  ". This step uses object-level scope.",
                "muted",
              );
            }
          }
        };
      }
    }
  }
  let version = 0;
  const run = button(actions, "Review migration", async () => {
    const ticket = ++version;
    state.report = undefined;
    run.disabled = true;
    result.textContent = "Reviewing dependencies…";
    try {
      const response = await fetch("./review", {
        method: "POST",
        headers: { "Content-Type": "application/sql" },
        body: input.value,
      });
      if (!response.ok) {
        throw Error(await response.text());
      }
      const report: Report = await response.json();
      if (ticket === version && panel.isConnected) {
        state.report = report;
        show(report);
      }
    } catch (e) {
      if (ticket === version) {
        result.textContent = String(e);
      }
    } finally {
      if (ticket === version) {
        run.disabled = false;
      }
    }
  });
  const example = commerce
    ? button(actions, "Try Commerce example", () => {
        setSql(
          "ALTER TABLE billing.invoices\n  ALTER COLUMN total TYPE integer USING total::integer;",
        );
        input.focus();
      })
    : undefined;
  if (example) {
    example.hidden = !!state.sql;
  }
  const file = el(actions, "input");
  file.type = "file";
  file.accept = ".sql";
  file.setAttribute("aria-label", "Load SQL file");
  file.onchange = async () => {
    const selected = file.files?.[0];
    if (!selected) {
      return;
    }
    const ticket = ++version;
    state.report = undefined;
    if (selected.size > 1048576) {
      run.disabled = false;
      result.textContent = "Choose a SQL file up to 1 MiB.";
      return;
    }
    run.disabled = true;
    try {
      const sql = strictUtf8.decode(await selected.arrayBuffer());
      if (ticket === version && panel.isConnected) {
        setSql(sql);
      }
    } catch {
      if (ticket === version) {
        result.textContent = "Unable to read the SQL file. Choose a UTF-8 file.";
        run.disabled = false;
      }
    }
  };
  function setSql(sql?: string) {
    version++;
    if (sql !== undefined) {
      input.value = sql;
    }
    state.sql = input.value;
    if (example) {
      example.hidden = !!state.sql;
    }
    state.report = undefined;
    run.disabled = false;
    result.replaceChildren();
  }
  input.oninput = () => setSql();
  if (state.report) {
    show(state.report);
  }
}
