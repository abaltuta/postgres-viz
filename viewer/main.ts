import {
  readSnapshot,
  readSnapshotBytes,
  type Evidence,
  type Relationship,
  type Snapshot,
  type SnapshotObject,
} from "./snapshot";
import { append, type Pair, SnapshotIndex } from "./snapshot-index";
import { createLabeler, identifier, objectLabel } from "./reference-label";
import { foldCase } from "./case-fold";
import { el, button } from "./dom";
import {
  migrationReview,
  type ReviewState,
  type Settings as TraceSettings,
  traceView,
} from "./trace";

declare const acquireVsCodeApi: undefined | (() => { postMessage(value: unknown): void });
const host = typeof acquireVsCodeApi === "function" ? acquireVsCodeApi() : undefined;
const tabs = [
  "Schema overview",
  "Orbital map",
  "Dependency matrix",
  "Arc diagram",
  "Reference index",
  "Object explorer",
  "Visual neighborhood",
  "Map",
  "Routes",
  "Schema focus",
  "Migration review",
] as const;
type Tab = (typeof tabs)[number];
type Direction = "incoming" | "outgoing";
const colors = ["#c18da6", "#a99ccb", "#80aca4", "#c3ac75", "#8da8c2", "#c39985"];
const $ = <T extends Element>(selector: string) => document.querySelector<T>(selector)!;
const workspace = $("#workspace");
const picker = $<HTMLInputElement>("#file");
const evidenceHighlightName = "pgviz-evidence";
const evidenceHighlights =
  typeof Highlight === "function" &&
  CSS.supports("selector(::highlight(" + evidenceHighlightName + "))")
    ? CSS.highlights
    : undefined;
const explorerSearch = '.explorer input[type="search"]';
const controlEndpoints = new WeakMap<Element, readonly string[]>();
type Disclosure = {
  details: HTMLDetailsElement;
  summary: HTMLElement;
  endpoints: readonly string[];
  signature: readonly (string | number | undefined)[];
};
let disclosures = new Map<string, Disclosure>();
let data: Snapshot;
let reviewState: ReviewState = { sql: "", available: false };
let traceSettings: TraceSettings = { incoming: true, depth: 3, exact: false };
let focusedPair: Pick<Pair, "source" | "target"> | undefined;
let index: SnapshotIndex;
let objects: ReadonlyMap<string, SnapshotObject> = new Map();
let columns: SnapshotIndex["columns"] = new Map();
let label: (id: string) => string;
let catalogMatches: ReturnType<typeof searchCatalog> | undefined;
let explorerView: ReturnType<typeof mountExplorer> | undefined;
let groups = new Map<string, SnapshotObject[]>();
const snapshotKinds = new Set<SnapshotObject["kind"]>();
const hiddenKinds = new Set<SnapshotObject["kind"]>();
const hiddenObjects = new Set<string>();
const titles = {
  table: "Tables",
  foreign: "Foreign tables",
  view: "Views",
  matview: "Materialized views",
  function: "Functions",
  procedure: "Procedures",
  constraint: "Constraints",
  index: "Indexes",
  trigger: "Triggers",
  policy: "Policies",
} satisfies Record<SnapshotObject["kind"], string>;

function endpointObject(id: string) {
  return objects.get(columns.get(id)?.objectId ?? id)!;
}

function visibleObject(object: SnapshotObject) {
  return !hiddenObjects.has(object.id) && !hiddenKinds.has(object.kind);
}

function visibleEndpoint(id: string) {
  return visibleObject(endpointObject(id));
}

function crossesOwners(p: Pair) {
  return index.owner(p.source) !== index.owner(p.target);
}

function visiblePair(p: Pair) {
  return visibleEndpoint(p.source) && visibleEndpoint(p.target);
}

function linksSchemas(p: Pair, source: string, target: string) {
  return objects.get(p.source)!.schema === source && objects.get(p.target)!.schema === target;
}

function visibleGroups() {
  if (!hiddenObjects.size && !hiddenKinds.size) {
    return groups;
  }
  const result = new Map<string, SnapshotObject[]>();
  for (const [schema, items] of groups) {
    const visible = items.filter(visibleObject);
    if (visible.length) {
      result.set(schema, visible);
    }
  }
  return result;
}

function visibilityControls() {
  const controls = $("#visibility .tools");
  controls.replaceChildren();
  const summary = $("#visibility summary");

  const reset = button(controls, "Show all", () => {
    hiddenObjects.clear();
    hiddenKinds.clear();
    visibilityControls();
    draw();
  });

  function describeVisibility() {
    const count = [...snapshotKinds].filter((kind) => !hiddenKinds.has(kind)).length;
    const filtered = [];

    if (count !== snapshotKinds.size) {
      filtered.push(`${count} of ${snapshotKinds.size} types`);
    }
    if (hiddenObjects.size) {
      filtered.push(`${hiddenObjects.size} individually hidden`);
    }

    reset.hidden = !filtered.length;
    summary.textContent =
      "Diagram visibility" + (filtered.length ? " (" + filtered.join(", ") + ")" : "");
  }

  describeVisibility();
  for (const kind of Object.keys(titles) as (keyof typeof titles)[]) {
    if (!snapshotKinds.has(kind)) {
      continue;
    }

    const label = el(controls, "label");
    const input = el(label, "input");
    input.type = "checkbox";
    input.value = kind;
    input.checked = !hiddenKinds.has(kind);
    label.append(titles[kind]);

    input.onchange = () => {
      if (input.checked) {
        hiddenKinds.delete(kind);
      } else {
        hiddenKinds.add(kind);
      }
      describeVisibility();
      draw();
    };
  }

  controls.append(reset);
}

function objectVisibility(parent: HTMLElement) {
  const hidden = hiddenObjects.has(objectId);
  const control = button(
    parent,
    hidden ? "Show object in diagrams" : "Hide object from diagrams",
    () => {
      if (hidden) {
        hiddenObjects.delete(objectId);
      } else {
        hiddenObjects.add(objectId);
      }
      visibilityControls();
      draw();
    },
  );
  control.disabled = hiddenKinds.has(objects.get(objectId)!.kind);
}
let tab: Tab = tabs[0];
let objectId = "",
  columnId = "",
  schema = "",
  targetSchema: { name: string; hadLinks: boolean } | undefined;
let pair: Pair | undefined,
  selectedPath: { direction: Direction; hops: Relationship[] } | undefined;
let depth: 1 | 2 = 2,
  direction: Direction = "incoming";
let visualDirection: typeof direction | "both" = "both";
let filter = "",
  zoom = 1,
  fit = false,
  revision = 0,
  hostedRevision: number | undefined;

function options(
  parent: Element,
  label: string,
  choices: [string, string][],
  value: string,
  change: (value: string) => void,
) {
  const wrap = el(parent, "label", label + " ");
  const select = el(wrap, "select");
  for (const [id, name] of choices) {
    select.add(new Option(name, id));
  }
  select.value = value;
  select.dataset.workspaceControl = JSON.stringify(["select", label]);
  select.onchange = () => activateWorkspaceControl(select, true, () => change(select.value), true);
  return select;
}

function swatch(name: string) {
  return colors[[...groups.keys()].indexOf(name) % colors.length]!;
}

function openEndpoint(id: string, next: Tab = tab, destination?: string) {
  traceSettings.pin = destination ? { path: [id, destination], step: 1 } : undefined;
  const column = columns.get(id);
  objectId = column?.objectId ?? id;
  columnId = column?.id ?? "";
  pair = undefined;
  selectedPath = undefined;
  const preservePane = tab === next && tab !== tabs[5] && tab !== tabs[6];
  tab = next;
  draw(preservePane);
}

function openPair(value: Pair) {
  pair = value;
  objectId = value.source;
  columnId = "";
  selectedPath = undefined;
  draw(true);
}

function error(message: string) {
  const node = $<HTMLElement>("#error");
  node.textContent = message;
  node.hidden = !message;
}

function load(
  next: Snapshot,
  source: "file" | "editor" | "server",
  preserve = false,
  nextHostedRevision?: number,
) {
  const nextIndex = new SnapshotIndex(next);
  preserve = preserve && data.database === next.database;

  const search = preserve
    ? workspace.querySelector<HTMLInputElement>(explorerSearch + ":focus")
    : null;
  const searchSelection = search
    ? ([
        search.selectionStart,
        search.selectionEnd,
        search.selectionDirection ?? undefined,
      ] as const)
    : undefined;
  const focused = preserve ? document.activeElement : null;
  const visibilityCheckbox = '#visibility .tools input[type="checkbox"]';
  const focusedVisibilityKind =
    focused instanceof HTMLInputElement && focused.matches(visibilityCheckbox)
      ? focused.value
      : undefined;
  const focusedKey =
    focused instanceof HTMLElement || focused instanceof SVGElement
      ? focused.dataset.workspaceControl
      : undefined;

  const previousDisclosures = disclosures;
  const previousObjects = objects;
  const previousColumns = columns;

  data = next;
  // POST /review sends only SQL, so the displayed snapshot must be the server's.
  reviewState = { sql: "", available: source === "server" };
  palette.close();
  index = nextIndex;
  hostedRevision = nextHostedRevision;
  objects = index.objects;
  columns = index.columns;
  label = createLabeler(objects, columns);

  function sameEndpoint(id: string): boolean {
    const oldColumn = previousColumns.get(id);
    if (oldColumn) {
      const current = columns.get(id);
      return (
        current?.name === oldColumn.name &&
        current.objectId === oldColumn.objectId &&
        sameEndpoint(current.objectId)
      );
    }

    const oldObject = previousObjects.get(id);
    const current = objects.get(id);
    return (
      !!oldObject &&
      !!current &&
      oldObject.kind === current.kind &&
      oldObject.name === current.name &&
      oldObject.schema === current.schema &&
      oldObject.parentId === current.parentId &&
      (!current.parentId || sameEndpoint(current.parentId))
    );
  }

  catalogMatches = undefined;
  explorerView = undefined;

  groups = new Map();
  snapshotKinds.clear();
  for (const o of data.objects) {
    snapshotKinds.add(o.kind);
    append(groups, o.schema, o);
  }
  const pairs = index.objectPairs;
  if (
    !preserve ||
    (focusedPair && (!sameEndpoint(focusedPair.source) || !sameEndpoint(focusedPair.target)))
  ) {
    focusedPair = undefined;
  }
  if (traceSettings.pin && !traceSettings.pin.path.every(sameEndpoint)) {
    traceSettings.pin = undefined;
  }

  if (!preserve) {
    traceSettings = { incoming: true, depth: 3, exact: false };
    hiddenObjects.clear();
    hiddenKinds.clear();
    tab = tabs[0];
    filter = "";
    direction = "incoming";
    visualDirection = "both";
    depth = 2;
    zoom = 1;
    fit = false;
  }

  for (const id of hiddenObjects) {
    if (!sameEndpoint(id)) {
      hiddenObjects.delete(id);
    }
  }
  if (
    !preserve ||
    selectedPath?.hops.some(
      (r) =>
        !sameEndpoint(r.source) ||
        !sameEndpoint(r.target) ||
        (r.constraintId && !sameEndpoint(r.constraintId)),
    )
  ) {
    selectedPath = undefined;
  }

  const selectedSchema = schema;
  if (!preserve || !sameEndpoint(objectId)) {
    const previousSchema = previousObjects.get(objectId)?.schema;
    const sameSchema = previousSchema === undefined ? undefined : groups.get(previousSchema);
    const survives = (o: SnapshotObject) => sameEndpoint(o.id);
    const selected = preserve
      ? (sameSchema?.find(survives) ?? next.objects.find(survives))
      : undefined;
    objectId = (selected ?? next.objects[0])?.id ?? "";
  }
  if (!preserve || !groups.has(schema)) {
    schema = objects.get(objectId)?.schema ?? "";
  }
  if (!preserve || !sameEndpoint(columnId) || columns.get(columnId)?.objectId !== objectId) {
    columnId = "";
  }

  if (!preserve) {
    targetSchema = undefined;
  } else if (targetSchema) {
    const target = targetSchema.name;
    const hasLinks = pairs.some(
      (p) => crossesOwners(p) && visiblePair(p) && linksSchemas(p, selectedSchema, target),
    );
    if (hasLinks) {
      targetSchema.hadLinks = true;
    } else {
      const shownGroups = visibleGroups();
      if (targetSchema.hadLinks || !shownGroups.has(selectedSchema) || !shownGroups.has(target)) {
        targetSchema = undefined;
      }
    }
  }

  const previousPair = pair;
  pair =
    preserve &&
    previousPair &&
    sameEndpoint(previousPair.source) &&
    sameEndpoint(previousPair.target)
      ? pairs.find((p) => p.source === previousPair.source && p.target === previousPair.target)
      : undefined;

  error("");
  visibilityControls();
  $("h1").textContent = next.database;
  $("#stats").textContent = [
    groups.size + " schemas",
    objects.size + " objects",
    columns.size + " columns",
    pairs.filter(crossesOwners).length + " external object links",
  ].join(" / ");
  draw(preserve);

  if (searchSelection) {
    const replacement = workspace.querySelector<HTMLInputElement>(explorerSearch);
    replacement?.focus({ preventScroll: true });
    replacement?.setSelectionRange(...searchSelection);
  } else if (focusedVisibilityKind !== undefined) {
    const visibility = $<HTMLDetailsElement>("#visibility");
    if (visibility.open && !visibility.hidden) {
      document
        .querySelector<HTMLInputElement>(
          `${visibilityCheckbox}[value="${CSS.escape(focusedVisibilityKind)}"]`,
        )
        ?.focus({ preventScroll: true });
    }
  } else if (focused && focusedKey && (controlEndpoints.get(focused) ?? []).every(sameEndpoint)) {
    workspaceControl(focusedKey)?.focus({ preventScroll: true });
  }

  if (preserve) {
    let focus: Disclosure | undefined;
    for (const [key, current] of disclosures) {
      const previous = previousDisclosures.get(key);
      if (
        !previous ||
        current.signature.length !== previous.signature.length ||
        !current.signature.every((value, i) => value === previous.signature[i]) ||
        current.endpoints.length !== previous.endpoints.length ||
        !current.endpoints.every((id, i) => id === previous.endpoints[i] && sameEndpoint(id))
      ) {
        continue;
      }
      current.details.open = previous.details.open;
      if (focused === previous.summary) {
        focus = current;
      }
    }

    if (focus) {
      const container = focus.details.parentElement?.closest("details");
      if (container) {
        container.open = true;
      }
      focus.summary.focus({ preventScroll: true });
    }
  }
}

function fail(err: unknown) {
  error(err instanceof Error ? err.message : String(err));
}
picker.onchange = async () => {
  const file = picker.files?.[0];
  if (!file) {
    return;
  }
  const ticket = ++revision;
  try {
    const bytes = await file.arrayBuffer();
    if (ticket === revision) {
      load(readSnapshotBytes(bytes), "file");
    }
  } catch (err) {
    if (ticket === revision) {
      fail(err);
    }
  } finally {
    if (ticket === revision) {
      picker.value = "";
    }
  }
};
$<HTMLSelectElement>("#mode").onchange = (event) => {
  document.documentElement.dataset.mode = (event.target as HTMLSelectElement).value;
};
const palette = el(document.body, "dialog", undefined, "palette");
const termInput = el(palette, "input");
termInput.placeholder = "Search objects, columns and commands";
termInput.setAttribute("aria-label", termInput.placeholder);
const results = el(palette, "div");
let choice = 0;
function selectTab(title: Tab) {
  tab = title;
  selectedPath = undefined;
  draw();
}

function showResults() {
  results.replaceChildren();
  choice = 0;
  const term = foldCase(termInput.value.trim());
  function add(text: string, run: () => void) {
    button(
      results,
      text,
      () => {
        palette.close();
        run();
      },
      "entry",
    );
  }
  for (const title of tabs) {
    if (foldCase(title).includes(term)) {
      add(title, () => selectTab(title));
    }
  }
  if (term) {
    const matches = searchCatalog(term, 80 - results.childElementCount);
    for (const o of matches.visible) {
      if (matchesObject(o, term)) {
        add(label(o.id), () => openEndpoint(o.id, tabs[7]));
      }
      for (const c of matches.matches.get(o.id) ?? []) {
        add(label(c.id), () => openEndpoint(c.id, tabs[7]));
      }
    }
  }
  results.firstElementChild?.classList.add("current");
  if (!results.childElementCount) {
    el(results, "p", "No matches.");
  }
  results.scrollTop = 0;
}
function openPalette() {
  termInput.value = "";
  showResults();
  palette.showModal();
  termInput.focus();
}
termInput.oninput = showResults;
termInput.onkeydown = (e) => {
  const items = results.querySelectorAll("button");
  if (!items.length) {
    return;
  }
  if (e.key === "Enter") {
    e.preventDefault();
    items[choice]?.click();
  }
  if (e.key === "ArrowUp" || e.key === "ArrowDown") {
    e.preventDefault();
    items[choice]?.classList.remove("current");
    choice = (choice + items.length + (e.key === "ArrowUp" ? -1 : 1)) % items.length;
    items[choice]?.classList.add("current");
    items[choice]?.scrollIntoView({ block: "nearest" });
  }
};
document.addEventListener("keydown", (e) => {
  if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k" && objects.size) {
    e.preventDefault();
    if (palette.open) {
      palette.close();
    } else {
      openPalette();
    }
  }
});
if (host) {
  window.addEventListener("message", ({ data: msg }) => {
    if (msg?.type === "snapshot" && typeof msg.revision === "number") {
      ++revision;
      try {
        const preserve = hostedRevision !== undefined && msg.preserveSelection !== false;
        load(readSnapshot(msg.snapshot), "editor", preserve, msg.revision);
      } catch (err) {
        fail(err);
      }
    } else if (msg?.type === "error") {
      error(String(msg.message));
    }
  });
  host.postMessage({ type: "ready" });
} else if (new URLSearchParams(location.search).get("source") === "cli") {
  const ticket = ++revision;
  fetch("./snapshot.json")
    .then(async (response) => {
      if (!response.ok) {
        throw Error("Snapshot request failed (" + response.status + ")");
      }
      const bytes = await response.arrayBuffer();
      if (ticket === revision) {
        load(readSnapshotBytes(bytes), "server");
      }
    })
    .catch((err) => {
      if (ticket === revision) {
        fail(err);
      }
    });
}

function draw(preservePane = false) {
  const pane = tab === tabs[0] ? "" : tab === tabs[5] || tab === tabs[6] ? ".catalog" : ".pan";
  const previousPane = preservePane && pane ? workspace.querySelector(pane) : null;
  const offsets = previousPane && ([previousPane.scrollLeft, previousPane.scrollTop] as const);

  const nav = $("nav");
  if (!nav.childElementCount) {
    button($("header"), "Find object or column", () => {
      if (tab !== tabs[5] && tab !== tabs[6]) {
        selectTab(tabs[5]);
      }
      const search = $<HTMLInputElement>(explorerSearch);
      search.focus();
      search.select();
    });
    button($("header"), "Commands  ⌘/Ctrl K", openPalette, "command-trigger");
    for (const title of tabs) {
      button(nav, title, () => selectTab(title));
    }
  }
  $<HTMLButtonElement>("header button").disabled = !objects.size;
  $<HTMLButtonElement>(".command-trigger").disabled = !objects.size;
  for (const b of nav.children) {
    if (b.textContent === tab) {
      b.setAttribute("aria-current", "page");
    } else {
      b.removeAttribute("aria-current");
    }
  }

  evidenceHighlights?.delete(evidenceHighlightName);
  if (!objects.size || pane !== ".catalog") {
    explorerView = undefined;
  }
  if (!explorerView) {
    workspace.replaceChildren();
  }
  disclosures = new Map();
  $<HTMLDetailsElement>("#visibility").hidden =
    !objects.size ||
    tab === tabs[5] ||
    tab === "Map" ||
    tab === "Routes" ||
    tab === "Migration review";

  if (!objects.size) {
    el(workspace, "p", "This snapshot contains no objects.", "muted");
    return;
  }

  if (tab === tabs[0] || tab === "Schema focus") {
    overview();
  } else if (tab === "Migration review") {
    migrationReview(workspace, reviewState, data.database === "commerce", (id) => {
      traceSettings = { incoming: true, depth: 3, exact: false };
      openEndpoint(id, tabs[7]);
    });
  } else if (tab === tabs[7] || tab === tabs[8]) {
    traceView(workspace, data, index, columnId || objectId, tab === tabs[8], traceSettings, {
      label,
      go: (id) => openEndpoint(id, tab),
      search: openPalette,
      inspect: inspectRelationships,
      clearInspection,
      redraw: draw,
    });
  } else if (pane === ".catalog") {
    if (explorerView) {
      explorerView.update();
    } else {
      explorerView = mountExplorer();
    }
    explorer(explorerView.main);
    if (!preservePane) {
      explorerView.catalog.scrollTo(0, 0);
    }
  } else {
    maps();
  }

  if (offsets) {
    workspace.querySelector(pane)?.scrollTo(...offsets);
  }
}

function layout(cls = "") {
  const grid = el(workspace, "div", undefined, "layout " + cls);
  return [el(grid, "section"), el(grid, "aside")] as const;
}

function catalogSections(
  parent: HTMLElement,
  items: SnapshotObject[],
  render: (group: HTMLElement, item: SnapshotObject) => void,
) {
  const byKind = new Map<string, SnapshotObject[]>();
  for (const item of items) {
    append(byKind, item.kind, item);
  }
  for (const [kind, title] of Object.entries(titles)) {
    const members = byKind.get(kind);
    if (!members) {
      continue;
    }
    const group = el(parent, "section", undefined, "catalog-section");
    el(group, "h3", title);
    for (const item of members.sort((a, b) => label(a.id).localeCompare(label(b.id)))) {
      render(group, item);
    }
  }
}

function overview() {
  const shownGroups = visibleGroups();
  const links = new Map<string, Map<string, Pair[]>>();
  const degree = new Map<string, number>();
  for (const p of index.objectPairs) {
    if (!crossesOwners(p) || !visiblePair(p)) {
      continue;
    }
    for (const id of [p.source, p.target]) {
      degree.set(id, (degree.get(id) ?? 0) + 1);
    }
    const source = objects.get(p.source)!.schema;
    let row = links.get(source);
    if (!row) {
      links.set(source, (row = new Map()));
    }
    append(row, objects.get(p.target)!.schema, p);
  }
  if (tab === "Schema focus") {
    return schemaFocus(shownGroups, links);
  }
  const [main, aside] = layout();
  let selected: HTMLButtonElement | null;

  function select(control: HTMLButtonElement, name: string, target?: typeof targetSchema) {
    selected?.setAttribute("aria-pressed", "false");
    selected = control;
    control.setAttribute("aria-pressed", "true");
    schema = name;
    targetSchema = target;
    disclosures.clear();
    aside.replaceChildren();
    schemaDetails(aside, links);
  }

  el(main, "h2", "Schemas");
  const cards = el(main, "div", undefined, "cards");
  const kinds = [...snapshotKinds].filter((kind) => !hiddenKinds.has(kind));
  if (!shownGroups.size) {
    el(main, "p", "No visible objects.", "muted");
  }
  for (const [name, items] of shownGroups) {
    const card = mapButton(
      cards,
      "",
      JSON.stringify(["schema", name]),
      () => select(card, name),
      "card",
      name === schema && targetSchema === undefined,
    );
    card.style.setProperty("--swatch", swatch(name));
    el(card, "strong", name, "mono");
    el(card, "small", items.length + " objects");

    const bar = el(card, "span", undefined, "bar");
    for (const [i, kind] of kinds.entries()) {
      const count = items.filter((o) => o.kind === kind).length;
      if (count) {
        const part = el(bar, "i");
        part.style.flex = String(count);
        part.style.setProperty("--swatch", colors[i % colors.length]!);
        part.title = count + " " + kind;
      }
    }

    const hub = items.reduce((a, b) =>
      (degree.get(a.id) ?? 0) >= (degree.get(b.id) ?? 0) ? a : b,
    );
    el(card, "small", hub.name + " · " + (degree.get(hub.id) ?? 0) + " links");
  }

  const legend = el(main, "div", undefined, "key");
  kinds.forEach((k, i) =>
    el(legend, "span", k).style.setProperty("--swatch", colors[i % colors.length]!),
  );

  el(main, "h2", "Schema dependencies");
  el(main, "p", "Read across a row to see which schemas it depends on.", "muted");
  const table = el(el(main, "div", undefined, "pan"), "table");
  const head = el(table, "tr");
  el(head, "th", "From / to");
  for (const name of shownGroups.keys()) {
    el(head, "th", name);
  }

  for (const name of shownGroups.keys()) {
    const row = el(table, "tr");
    el(row, "th", name);
    for (const target of shownGroups.keys()) {
      const count = links.get(name)?.get(target)?.length ?? 0;
      const b = mapButton(
        el(row, "td"),
        String(count),
        JSON.stringify(["schema-pair", name, target]),
        () => select(b, name, { name: target, hadLinks: count > 0 }),
        undefined,
        name === schema && targetSchema?.name === target,
      );
      b.setAttribute("aria-label", name + " depends on " + target + ", " + count + " links");
      if (count) {
        b.style.setProperty("--link-weight", Math.min(count * 8, 40) + "%");
      }
    }
  }

  selected = main.querySelector('button[aria-pressed="true"]');
  schemaDetails(aside, links);
}

function count(n: number, noun: string) {
  return n + " " + noun + (n === 1 ? "" : "s");
}

function schemaFocus(
  shown: Map<string, SnapshotObject[]>,
  links: Map<string, Map<string, Pair[]>>,
) {
  const panel = el(workspace, "section", undefined, "trace-panel schema-focus");
  const names = [...shown.keys()];
  if (!names.length) {
    el(panel, "p", "No visible objects.", "muted");
    return;
  }
  const center = shown.has(schema) ? schema : names[0]!;
  const heading = el(panel, "div", undefined, "tools");
  el(heading, "h2", "Schema focus");
  options(
    heading,
    "Focus schema",
    names.map((n) => [n, n]),
    center,
    (n) => {
      schema = n;
      targetSchema = undefined;
      focusedPair = undefined;
      draw();
    },
  );
  button(heading, "Schema overview", () => selectTab("Schema overview"));
  button(heading, "Orbital map", () => selectTab("Orbital map"));
  el(
    panel,
    "p",
    "Direct dependencies only. Each arrow points to the schema being used. One object pair can include several column relationships.",
    "muted",
  );
  if (data.diagnostics.warnings.length || data.diagnostics.unresolved.length) {
    el(
      panel,
      "p",
      "Coverage may be incomplete. See analysis diagnostics in Schema overview.",
      "muted",
    );
  }
  const neighbors = names.filter((n) => n !== center);
  const incoming = neighbors.map((n) => links.get(n)?.get(center)).filter((p) => p !== undefined);
  const outgoing = neighbors.map((n) => links.get(center)?.get(n)).filter((p) => p !== undefined);
  const within = links.get(center)?.get(center) ?? [];
  const buckets = [...incoming, ...outgoing, within];
  const matches = (p: Pair) => p.source === focusedPair?.source && p.target === focusedPair.target;
  const active = buckets.find((ps) => ps.some(matches)) ?? buckets[0]!;
  const selected = active.find(matches) ?? active[0];
  const flow = el(panel, "div", undefined, "schema-flow");
  function summary(ps: Pair[]) {
    const total = ps.reduce((n, p) => n + p.relationships.length, 0);
    return count(ps.length, "object pair") + " · " + count(total, "relationship");
  }
  function choose(p: Pair) {
    focusedPair = { source: p.source, target: p.target };
    draw();
  }
  function lane(groups: Pair[][], incoming: boolean) {
    const side = el(flow, "div", undefined, incoming ? "schema-in" : "schema-out");
    el(
      side,
      "h3",
      (incoming ? "Uses " + center : center + " uses") +
        " · " +
        count(
          groups.reduce((sum, g) => sum + g.length, 0),
          "pair",
        ),
    );
    if (!groups.length) {
      el(side, "p", "None recorded", "muted");
    }
    for (const ps of groups.sort((a, b) => b.length - a.length)) {
      const p = ps[0]!;
      const name = objects.get(incoming ? p.source : p.target)!.schema;
      const mutual = links.get(center)?.has(name) && links.get(name)?.has(center);
      const b = mapButton(
        side,
        "",
        JSON.stringify(["neighbor", center, incoming, name]),
        () => choose(p),
        "entry",
        ps === active,
      );
      el(b, "strong", name);
      if (mutual) {
        el(b, "span", "Both ways", "reciprocal");
      }
      el(b, "small", summary(ps));
    }
  }
  lane(incoming, true);
  const hub = el(flow, "div", undefined, "schema-hub");
  el(hub, "strong", center, "mono");
  el(hub, "span", count(shown.get(center)!.length, "object"));
  if (within.length) {
    mapButton(
      hub,
      "Within " + center + " · " + count(within.length, "pair"),
      "within",
      () => choose(within[0]!),
      undefined,
      active === within,
    );
  }
  lane(outgoing, false);
  if (!selected) {
    return;
  }
  const from = objects.get(selected.source)!.schema;
  const to = objects.get(selected.target)!.schema;
  const reverse = from === to ? undefined : links.get(to)?.get(from);
  if (reverse) {
    const p = reverse[0]!;
    const bar = el(panel, "div", undefined, "tools reverse");
    const note =
      reverse.length === 1 && p.relationships.length === 1
        ? label(p.source) + " " + p.relationships[0]!.kind + " " + label(p.target)
        : to + " uses " + from + " · " + summary(reverse);
    el(bar, "span", "Also in reverse · " + note);
    mapButton(bar, "Show reverse", "reverse", () => choose(p));
  }
  const bar = el(panel, "div", undefined, "tools");
  el(bar, "h2", from === to ? "Within " + from : from + " uses " + to);
  el(bar, "small", summary(active));
  button(bar, "Inspect in Map", () => {
    traceSettings = { incoming: false, depth: 3, exact: false };
    openEndpoint(selected.source, "Map", selected.target);
  });
  const grid = el(panel, "div", undefined, "inspection");
  const choices = el(grid, "div", undefined, "list");
  for (const p of active) {
    const b = mapButton(
      choices,
      "",
      JSON.stringify(["boundary", p.source, p.target]),
      () => choose(p),
      "entry",
      p === selected,
      [p.source, p.target],
    );
    el(b, "strong", label(p.source) + " → " + label(p.target));
    el(
      b,
      "small",
      [...new Set(p.relationships.map((r) => r.kind))].join(", ") +
        " · " +
        count(p.relationships.length, "relationship"),
    );
  }
  inspectRelationships(el(grid, "div"), selected.relationships);
}

function schemaDetails(aside: HTMLElement, links: Map<string, Map<string, Pair[]>>) {
  el(aside, "h2", targetSchema === undefined ? schema : schema + " → " + targetSchema.name);
  const list = el(aside, "div", undefined, "list");
  if (targetSchema === undefined) {
    button(aside, "Focus schema", () => selectTab("Schema focus"));
    catalogSections(list, groups.get(schema) ?? [], (group, o) => {
      button(group, objectLabel(o, objects, false), () => openEndpoint(o.id, tabs[6]), "entry");
    });
  } else {
    const matches = links.get(schema)?.get(targetSchema.name) ?? [];
    if (matches.length) {
      targetSchema.hadLinks = true;
    }
    for (const p of matches) {
      button(
        list,
        label(p.source) + " → " + label(p.target),
        () => {
          tab = tabs[4];
          openPair(p);
        },
        "entry",
      );
    }
    if (!matches.length) {
      el(list, "p", "No direct dependencies in this direction.", "muted");
    }
  }

  const diagnostics = data.diagnostics;
  if (diagnostics.warnings.length || diagnostics.unresolved.length) {
    const details = el(aside, "details");
    const summary = el(details, "summary", "Analysis diagnostics");
    for (const msg of diagnostics.warnings) {
      el(details, "p", msg);
    }
    for (const ref of diagnostics.unresolved) {
      el(details, "p", label(ref.ownerId) + " · " + ref.identifier + " · " + ref.reason);
    }

    disclosures.set(JSON.stringify(["diagnostics", schema, targetSchema?.name]), {
      details,
      summary,
      endpoints: diagnostics.unresolved.map((ref) => ref.ownerId),
      signature: [
        diagnostics.warnings.length,
        ...diagnostics.warnings,
        ...diagnostics.unresolved.flatMap((ref) => [ref.ownerId, ref.identifier, ref.reason]),
      ],
    });
  }
}

function svg<K extends keyof SVGElementTagNameMap>(
  parent: Element,
  tag: K,
  attrs: Record<string, string | number>,
  text?: string,
) {
  const node = document.createElementNS("http://www.w3.org/2000/svg", tag);
  for (const [key, value] of Object.entries(attrs)) {
    node.setAttribute(key, String(value));
  }
  if (text !== undefined) {
    node.textContent = text;
  }
  parent.append(node);
  return node;
}

function workspaceControl(key: string) {
  return workspace.querySelector<HTMLElement | SVGElement>(
    `[data-workspace-control="${CSS.escape(key)}"]`,
  );
}

function bindWorkspaceControl(
  control: HTMLElement | SVGElement,
  key: string,
  endpoints: readonly string[],
) {
  control.dataset.workspaceControl = key;
  controlEndpoints.set(control, endpoints);
}

function activateWorkspaceControl(
  control: HTMLElement | SVGElement,
  restoreFocus: boolean,
  activate: () => void,
  preventScroll = false,
) {
  const key = control.dataset.workspaceControl;
  const restore = key !== undefined && restoreFocus && document.activeElement === control;
  const context = tab;
  if (!restoreFocus && document.activeElement === control) {
    control.blur();
  }
  activate();
  if (restore && tab === context && document.activeElement !== control) {
    workspaceControl(key)?.focus({ preventScroll });
  }
}

function mapButton(
  parent: Element,
  title: string,
  key: string,
  fn: () => void,
  cls?: string,
  active?: boolean,
  endpoints: readonly string[] = [],
) {
  const control = button(
    parent,
    title,
    (event) => activateWorkspaceControl(control, event.detail === 0, fn, tab === tabs[4]),
    cls,
    active,
  );
  bindWorkspaceControl(control, key, endpoints);
  return control;
}

function svgButton(
  parent: Element,
  title: string,
  fn: () => void,
  cls: string,
  key: string,
  endpoints: readonly string[],
) {
  const g = svg(parent, "g", { role: "button", tabindex: 0, "aria-label": title, class: cls });
  bindWorkspaceControl(g, key, endpoints);
  svg(g, "title", {}, title);
  const preserveScroll = tab !== tabs[6];
  g.addEventListener("click", (event) =>
    activateWorkspaceControl(g, event.detail === 0, fn, preserveScroll),
  );
  g.addEventListener("keydown", (event) => {
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      activateWorkspaceControl(g, true, fn, preserveScroll);
    }
  });
  return g;
}

function maps() {
  const shownGroups = visibleGroups();
  const shownPairs = index.objectPairs.filter(visiblePair);
  const [main, aside] = layout();

  const tools = el(main, "div", undefined, "tools");
  const picker = options(
    tools,
    "Inspect object",
    data.objects.map((o) => [o.id, label(o.id)]),
    objectId,
    (id) => inspect(id),
  );
  let resize = () => {};
  let highlight = () => {};

  function inspect(id: string, link?: Pair) {
    objectId = id;
    columnId = "";
    selectedPath = undefined;
    pair = link;
    if (picker.value !== id) {
      picker.value = id;
    }

    highlight();
    aside.replaceChildren();
    clearInspection();
    mapDetails(aside, inspectPair);
  }

  function inspectPair(p: Pair) {
    inspect(p.source, p);
  }

  function scale(value: number) {
    zoom = value;
    resize();
    pan.scrollTo(0, 0);
  }

  if (tab !== tabs[4]) {
    mapButton(tools, "Zoom out", "zoom-out", () => {
      scale(Math.max(0.5, zoom - 0.25));
    });
    mapButton(tools, "Fit", "fit", () => {
      fit = true;
      scale(1);
    });
    mapButton(tools, "Zoom in", "zoom-in", () => {
      scale(Math.min(4, zoom + 0.25));
    });
  }

  const legend = el(main, "div", undefined, "key");
  for (const name of shownGroups.keys()) {
    el(legend, "span", name).style.setProperty("--swatch", swatch(name));
  }

  const pan = el(main, "div", undefined, "pan");

  if (!shownGroups.size) {
    el(pan, "p", "No visible objects.", "muted");
  } else if (tab === tabs[4]) {
    const board = el(pan, "div", undefined, "board");
    const outgoing = new Map<string, Pair[]>();
    for (const p of shownPairs) {
      append(outgoing, p.source, p);
    }

    highlight = () => {
      for (const active of board.querySelectorAll('[aria-pressed="true"]')) {
        active.setAttribute("aria-pressed", "false");
      }
      workspaceControl(JSON.stringify(["object", objectId]))?.setAttribute("aria-pressed", "true");
      if (pair) {
        workspaceControl(JSON.stringify(["pair", pair.source, pair.target]))?.setAttribute(
          "aria-pressed",
          "true",
        );
      }
    };

    for (const [name, items] of shownGroups) {
      const tile = el(board, "section", undefined, "tile");
      tile.style.setProperty("--swatch", swatch(name));
      el(tile, "h3", name);
      for (const o of items) {
        const row = el(tile, "div", undefined, "list");
        mapButton(
          row,
          objectLabel(o, objects, false),
          JSON.stringify(["object", o.id]),
          () => inspect(o.id),
          "entry",
          o.id === objectId,
          [o.id],
        );
        for (const p of outgoing.get(o.id) ?? []) {
          mapButton(
            row,
            "→ " + label(p.target),
            JSON.stringify(["pair", p.source, p.target]),
            () => inspectPair(p),
            "entry",
            p === pair,
            [p.source, p.target],
          );
        }
      }
    }
  } else {
    const ordered = [...shownGroups.values()].flat();
    const positions = new Map(ordered.map((o, i) => [o.id, i]));
    const orbit = tab === tabs[1],
      matrix = tab === tabs[2],
      n = ordered.length;
    const width = matrix
      ? Math.max(460, 200 + n * 18)
      : orbit
        ? Math.max(850, 320 + n * 6)
        : Math.max(760, n * 23 + 70);
    const height = matrix ? width : orbit ? width : 490;
    const root = svg(pan, "svg", { viewBox: "0 0 " + width + " " + height, "aria-label": tab });
    const wires = svg(root, "g", {}),
      marks = svg(root, "g", {});
    const size = (width - 200) / n,
      cy = orbit ? height / 2 : 208,
      radius = width * 0.31;

    const point = (i: number) => {
      const angle = ((i + 0.5) * 2 * Math.PI) / n - Math.PI / 2;
      return orbit
        ? { x: width / 2 + radius * Math.cos(angle), y: cy + radius * Math.sin(angle), angle }
        : { x: 35 + ((i + 0.5) * (width - 70)) / n, y: cy, angle: 0 };
    };

    if (matrix) {
      svg(wires, "rect", {
        x: 170,
        y: 170,
        width: size * n,
        height: size * n,
        fill: "var(--surface)",
        stroke: "var(--rule)",
      });
    }

    const nodes = new Map<string, SVGGElement>();
    for (const [i, o] of ordered.entries()) {
      const { x, y } = point(i),
        color = swatch(o.schema),
        active = objectId === o.id;
      const g = svgButton(
        marks,
        label(o.id),
        () => inspect(o.id),
        "",
        JSON.stringify(["object", o.id]),
        [o.id],
      );
      const name = objectLabel(o, objects, false);
      if (matrix) {
        const pos = 170 + (i + 0.5) * size;
        svg(g, "text", { x: 161, y: pos + 3, "text-anchor": "end" }, name);
        svg(g, "text", { x: pos, y: 160, transform: "rotate(-60 " + pos + " 160)" }, name);
        svg(g, "rect", { x: 164, y: pos - size / 2, width: 4, height: size, fill: color });
        svg(g, "rect", { y: 164, x: pos - size / 2, height: 4, width: size, fill: color });
      } else {
        svg(g, "circle", {
          cx: x,
          cy: y,
          r: active ? 6 : 4,
          fill: color,
          stroke: active ? "var(--accent)" : "var(--surface)",
        });
        nodes.set(o.id, g);
        if (orbit) {
          g.onmouseenter = g.onfocus = () => {
            if (!g.querySelector("text")) {
              orbitLabels(o.id);
            }
          };
          g.onmouseleave = g.onblur = () => {
            if (!g.matches(":hover, :focus")) {
              orbitLabels();
            }
          };
        } else {
          svg(g, "text", { x, y: y + 175, transform: `rotate(-67 ${x} ${y + 175})` }, name);
        }
      }
    }

    const touches = (p: Pair) =>
      pair ? p === pair : p.source === objectId || p.target === objectId;
    const directed = new Set<number>();
    if (orbit) {
      for (const p of shownPairs) {
        directed.add(positions.get(p.source)! * n + positions.get(p.target)!);
      }
    }
    const links = shownPairs.map((p) => {
      const active = touches(p);
      const a = positions.get(p.source)!,
        b = positions.get(p.target)!;
      const g = svgButton(
        wires,
        label(p.source) + " → " + label(p.target),
        () => inspectPair(p),
        active ? "" : "dim",
        JSON.stringify(["pair", p.source, p.target]),
        [p.source, p.target],
      );

      if (matrix) {
        svg(g, "rect", {
          x: 170 + b * size + 1,
          y: 170 + a * size + 1,
          width: size - 2,
          height: size - 2,
          rx: 2,
          fill: active ? "var(--accent)" : swatch(objects.get(p.source)!.schema),
        });
      } else {
        const start = point(a),
          end = point(b);
        let control;
        if (orbit) {
          const dx = end.x - start.x,
            dy = end.y - start.y;
          // The perpendicular offset changes sign for the reverse edge.
          const spread = directed.has(b * n + a) ? 24 / Math.hypot(dx, dy) : 0;
          const center = `${width / 2 - dy * spread} ${cy + dx * spread}`;
          control = center + " " + center;
        } else {
          const bow =
            Math.min(220, 20 + Math.sqrt(Math.abs(start.x - end.x)) * 7) * (a < b ? -1 : 1);
          control = start.x + " " + (cy + bow) + " " + end.x + " " + (cy + bow);
        }

        const d = "M" + start.x + " " + start.y + " C" + control + " " + end.x + " " + end.y;
        svg(g, "path", { d, class: "wire" + (active ? " selected" : "") });
        svg(g, "path", { d, class: "hit" });
      }
      return { p, g, active };
    });

    function orbitLabels(reveal?: string) {
      marks.querySelectorAll(".caption").forEach((node) => node.remove());
      const font = width / (60 * Math.max(1, zoom));
      const gap = font * 1.5;
      const rows = Math.floor((radius * 1.35) / gap);
      const used = new Set<number>();
      // Reserve horizontal rows separately on each side of the ring.
      function place(i: number, name: string, color: string, node?: SVGGElement) {
        const { x, y } = point(i);
        const side = x < cy || (x - cy < font && i === 0) ? -1 : 1;
        const ideal = Math.round(((y - cy) * (node ? 1.18 : 1.35)) / gap);
        for (let d = 0; d <= rows * 2; d++) {
          const row = ideal + (d % 2 ? -(d + 1) / 2 : d / 2);
          const key = side * (row + rows + 1);
          if (Math.abs(row) > rows || used.has(key)) {
            continue;
          }
          used.add(key);
          const offset = row * gap;
          const dx = Math.sqrt(Math.max(0, (radius * 1.12) ** 2 - offset ** 2));
          const tx = cy + side * Math.max(font, dx, Math.abs(x - cy) + (node ? font : gap * 2));
          const ty = cy + offset;
          const group = svg(node ?? marks, "g", { class: "caption" });
          if (node) {
            svg(group, "line", { x1: x, y1: y, x2: tx, y2: ty, stroke: color });
          }
          const text = svg(
            group,
            "text",
            {
              x: tx + side * 5,
              y: ty,
              "dominant-baseline": "middle",
              "text-anchor": side < 0 ? "end" : "start",
            },
            name,
          );
          text.style.fontSize = font + "px";
          if (!node) {
            text.style.fill = color;
          }
          if (!node || node === nodes.get(objectId)) {
            text.style.fontWeight = "bold";
          }
          return;
        }
      }
      function labelObject(id: string) {
        const i = positions.get(id);
        if (i !== undefined) {
          const o = ordered[i]!;
          place(i, objectLabel(o, objects, false), swatch(o.schema), nodes.get(id));
        }
      }
      labelObject(objectId);
      if (reveal && reveal !== objectId) {
        labelObject(reveal);
      }
      let start = 0;
      for (const [schema, items] of shownGroups) {
        place(start + (items.length - 1) / 2, schema, swatch(schema));
        start += items.length;
      }
      const ids = new Set<string>();
      for (const { source, target } of shownPairs) {
        if (source === objectId) {
          ids.add(target);
        }
        if (target === objectId) {
          ids.add(source);
        }
      }
      if (zoom > 1) {
        const step = Math.ceil(n / (32 * (zoom - 1)));
        for (let i = 0; i < n; i += step) {
          ids.add(ordered[i]!.id);
        }
      }
      for (const id of ids) {
        if (id !== objectId && id !== reveal) {
          labelObject(id);
        }
      }
    }

    let previous = objectId;

    function mark(id: string, active: boolean) {
      const circle = nodes.get(id)?.querySelector("circle");
      circle?.setAttribute("r", active ? "6" : "4");
      circle?.setAttribute("stroke", active ? "var(--accent)" : "var(--surface)");
    }

    highlight = () => {
      if (previous !== objectId && !matrix) {
        mark(previous, false);
        mark(objectId, true);
        if (orbit) {
          resize();
        }
      }
      previous = objectId;

      // Put deselected links back in snapshot order, then raise active links
      // so crossing paths keep the same hit targets as a fresh render.
      let next: SVGGElement | null = null;
      for (let i = links.length - 1; i >= 0; i--) {
        const link = links[i]!;
        const { p, g } = link;
        const active = touches(p);
        if (link.active !== active) {
          link.active = active;
          g.setAttribute("class", active ? "" : "dim");
          if (matrix) {
            g.querySelector("rect")!.setAttribute(
              "fill",
              active ? "var(--accent)" : swatch(objects.get(p.source)!.schema),
            );
          } else {
            g.querySelector(".wire")!.classList.toggle("selected", active);
            if (!active) {
              wires.insertBefore(g, next);
            }
          }
        }
        if (!active) {
          next = g;
        }
      }

      if (matrix) {
        return;
      }
      for (const { g, active } of links) {
        if (active) {
          wires.append(g);
        }
      }
    };
    highlight();

    let fitted: { width: number; height: number } | undefined;
    resize = () => {
      if (orbit) {
        orbitLabels();
      }
      if ((fit && !fitted) || orbit) {
        // Measure at the original scale. Text bounds can round differently after zoom.
        root.removeAttribute("style");
        const bounds = marks.getBBox();
        const padding = 8;
        const left = Math.min(0, bounds.x - padding);
        const top = Math.min(0, bounds.y - padding);
        fitted = {
          width: Math.max(width, bounds.x + bounds.width + padding) - left,
          height: Math.max(height, bounds.y + bounds.height + padding) - top,
        };
        root.setAttribute("viewBox", `${left} ${top} ${fitted.width} ${fitted.height}`);
      }
      if (fit && fitted) {
        const widthAtMaxHeight = (zoom * fitted.width) / fitted.height;
        root.style.width = `min(${zoom * 100}%, calc(var(--pan-max-height) * ${widthAtMaxHeight}))`;
        root.style.minWidth = "0";
      } else {
        root.style.width = zoom * 100 + "%";
        root.style.minWidth = (orbit ? 640 : width) * zoom + "px";
      }
    };
    resize();
  }

  mapDetails(aside, inspectPair);
}

function mapDetails(aside: HTMLElement, select: (pair: Pair) => void) {
  el(aside, "small", pair ? "Directed dependency" : "Selected object");
  el(aside, "h2", pair ? label(pair.source) + " → " + label(pair.target) : label(objectId));
  if (pair) {
    for (const rel of pair.relationships) {
      evidence(aside, rel, "pair");
    }
  } else {
    objectDetail(aside);
    button(aside, "Visual neighborhood", () => openEndpoint(objectId, tabs[6]));
    objectVisibility(aside);
    const list = el(aside, "div", undefined, "list");
    for (const p of index.objectPairs) {
      if (p.source === objectId || p.target === objectId) {
        button(list, label(p.source) + " → " + label(p.target), () => select(p), "entry");
      }
    }
    if (!list.childElementCount) {
      el(list, "p", "No object links.", "muted");
    }
  }
}

function objectDetail(parent: Element) {
  const detail = objects.get(objectId)?.detail;
  if (detail) {
    el(parent, "pre", detail, "object-detail");
  }
}

function clearInspection() {
  evidenceHighlights?.delete(evidenceHighlightName);
  disclosures.clear();
}

function inspectRelationships(parent: HTMLElement, edges: Relationship[]) {
  const groups = new Map<string, Relationship[]>();
  for (const edge of edges) {
    append(groups, edge.kind === "fk" ? "fk:" + edge.constraintId : "edge:" + edge.id, edge);
  }
  const sets = [...groups.values()];
  const describe = (r: Relationship) => label(r.source) + " " + r.kind + " " + label(r.target);
  if (sets.length > 1) {
    options(
      parent,
      "Relationship",
      sets.map(([r], i) => [String(i), r!.kind === "fk" ? label(r!.constraintId!) : describe(r!)]),
      "0",
      (v) => show(sets[Number(v)]!),
    );
  }
  const body = el(parent, "div");
  function show(rows: Relationship[]) {
    clearInspection();
    body.replaceChildren();
    const first = rows[0]!;
    if (first.kind === "fk") {
      const proof = el(body, "section", undefined, "proof");
      el(proof, "small", first.provenance + " · foreign key");
      el(proof, "h3", label(first.constraintId!));
      for (const r of rows.sort((a, b) => a.position! - b.position!)) {
        el(proof, "p", label(r.source) + " → " + label(r.target), "mono");
      }
    } else {
      evidence(body, first, "trace");
    }
  }
  show(sets[0]!);
}

function relationshipEndpoints(r: Relationship) {
  return r.constraintId ? [r.source, r.target, r.constraintId] : [r.source, r.target];
}

function evidence(
  parent: Element,
  rel: Relationship,
  context: string,
  occurrenceOffsets?: (number | undefined)[],
) {
  const proof = el(parent, "section", undefined, "proof");
  el(proof, "small", rel.provenance + " · " + rel.kind);
  el(
    proof,
    "h3",
    label(rel.source) + (context === "trace" ? " " + rel.kind + " " : " → ") + label(rel.target),
  );
  if (rel.constraintId) {
    el(
      proof,
      "p",
      "Constraint " +
        label(rel.constraintId) +
        (rel.position === undefined ? "" : " · position " + rel.position),
    );
  }

  const records = index.evidenceFor(rel);

  function capturedDefinition(owner: string, sql: string, record?: Evidence) {
    const details = el(proof, "details");
    const summary = el(
      details,
      "summary",
      context === "trace" && record?.start === undefined
        ? "Definition for context · no SQL span recorded"
        : "Captured definition",
    );
    details.open = context === "trace" ? record === records[0] : !record?.snippet;

    // A relationship can appear in both a selected path and same-object details.
    disclosures.set(JSON.stringify(["definition", context, rel.id, record?.id]), {
      details,
      summary,
      endpoints: relationshipEndpoints(rel),
      signature: [
        rel.source,
        rel.target,
        rel.kind,
        rel.provenance,
        rel.constraintId,
        rel.position,
        owner,
        sql,
        record?.provenance,
        record?.snippet,
        record?.start,
        record?.end,
      ],
    });

    const definition = el(details, "pre");
    occurrenceOffsets?.push(record?.start, record?.end);
    if (record?.start !== undefined && record.end !== undefined) {
      if (evidenceHighlights) {
        if (record.start !== record.end) {
          definition.setAttribute("role", "group");
          definition.setAttribute(
            "aria-label",
            "Highlighted SQL: " + sql.slice(record.start, record.end),
          );
        }
        const text = document.createTextNode(sql);
        definition.append(text);
        const range = document.createRange();
        range.setStart(text, record.start);
        range.setEnd(text, record.end);

        let highlight = evidenceHighlights.get(evidenceHighlightName);
        if (!highlight) {
          highlight = new Highlight();
          evidenceHighlights.set(evidenceHighlightName, highlight);
        }
        highlight.add(range);
      } else {
        definition.append(sql.slice(0, record.start));
        el(definition, "mark", sql.slice(record.start, record.end));
        definition.append(sql.slice(record.end));
      }
    } else {
      definition.textContent = sql;
    }
  }

  if (!records.length) {
    const def =
      rel.kind === "selects" && columns.has(rel.source)
        ? index.definition(index.owner(rel.source))
        : undefined;
    if (def) {
      capturedDefinition(def.ownerId, def.sql);
    } else {
      el(proof, "p", "No SQL occurrence captured.", "muted");
    }
  }

  const snapshotRevision = hostedRevision;
  for (const rec of records) {
    el(proof, "small", label(rec.ownerId) + " · " + rec.provenance);
    if (rec.snippet && (context !== "trace" || rec.start === undefined)) {
      el(proof, "pre", rec.snippet);
    }
    const def = index.definition(rec.ownerId);
    if (def) {
      capturedDefinition(def.ownerId, def.sql, rec);
    }
    if (host && snapshotRevision !== undefined) {
      button(proof, "Open SQL in editor", () =>
        host.postMessage({ type: "openEvidence", evidenceId: rec.id, revision: snapshotRevision }),
      );
    }
  }
}

function matchesObject(object: SnapshotObject, term: string, owner = foldCase(label(object.id))) {
  // SQL labels double embedded quotes. Also accept the name as stored in PostgreSQL.
  return owner.includes(term) || (term.includes('"') && foldCase(object.name).includes(term));
}

function searchCatalog(term: string, remaining = Infinity) {
  const visible: SnapshotObject[] = [];
  const matches = new Map<string, Snapshot["columns"]>();
  const dot = term.indexOf(".");
  const prefix = term.slice(0, dot);
  const singleDot = term.lastIndexOf(".") === dot;
  const quoted = term.includes('"');

  // Views often repeat the same column names across many relations.
  const names = new Set<string>();
  for (const name of index.columnNames) {
    if (dot >= 0 && !name.includes(".")) {
      continue;
    }
    if (foldCase(name).includes(term) || (quoted && foldCase(identifier(name)).includes(term))) {
      names.add(name);
    }
  }

  for (const object of data.objects) {
    const owner = foldCase(label(object.id));
    const columns = index.columnsByObject.get(object.id) ?? [];
    // A match spanning the separator must start in the owner or at the dot.
    const across = dot >= 0 && (singleDot ? owner.endsWith(prefix) : owner.includes(prefix));
    const whole = matchesObject(object, term, owner);
    if (!whole && !across && !names.size) {
      continue;
    }

    const hits = whole
      ? columns
      : columns.filter(
          ({ name }) =>
            names.has(name) ||
            (across && (owner + "." + foldCase(identifier(name))).includes(term)),
        );
    if (!whole && !hits.length) {
      continue;
    }

    visible.push(object);
    if (whole) {
      remaining--;
    }
    matches.set(object.id, hits.length > remaining ? hits.slice(0, remaining) : hits);
    remaining -= hits.length;
    if (remaining <= 0) {
      break;
    }
  }

  return { term, visible, matches };
}

function mountExplorer() {
  const [side, main] = layout("explorer");
  el(side, "h2", "Objects and columns");
  const search = el(side, "input");
  search.type = "search";
  search.placeholder = "Find an object or column";
  search.setAttribute("aria-label", search.placeholder);
  search.value = filter;
  const catalog = el(side, "div", undefined, "catalog");

  function selectResult(event: MouseEvent, id: string) {
    const pointer = event.detail > 0;
    const previous = event.currentTarget as HTMLButtonElement;
    const restoreFocus = !pointer && document.activeElement === previous;
    if (pointer) {
      previous.blur();
    }

    const expands = !filter && id !== objectId && !columns.has(id);
    const scrollLeft = catalog.scrollLeft;
    const offset = pointer
      ? previous.getBoundingClientRect().top - catalog.getBoundingClientRect().top
      : 0;

    openEndpoint(id);
    const nextCatalog = workspace.querySelector<HTMLElement>(".catalog");
    const selected = nextCatalog?.querySelector<HTMLButtonElement>('.entry[aria-pressed="true"]');
    if (restoreFocus) {
      selected?.focus();
    }
    if (pointer && nextCatalog && selected) {
      // Earlier rows can collapse, so anchor the selected result and leave room for its first new column.
      const { top, bottom } = selected.getBoundingClientRect();
      const firstColumn = expands && selected.parentElement?.querySelector(".catalog-column");
      const resultBottom = firstColumn ? firstColumn.getBoundingClientRect().bottom : bottom;
      const visibleOffset = Math.max(0, nextCatalog.clientHeight - (resultBottom - top));
      nextCatalog.scrollTo(
        scrollLeft,
        top -
          nextCatalog.getBoundingClientRect().top -
          Math.min(Math.max(0, offset), visibleOffset),
      );
    }
  }

  function appendColumns(row: HTMLElement, cols: Snapshot["columns"]) {
    for (const c of cols) {
      const cb = button(
        row,
        c.name,
        (event) => selectResult(event, c.id),
        "entry catalog-column",
        columnId === c.id,
      );
      bindWorkspaceControl(cb, JSON.stringify(["catalog", c.id]), [c.id]);
      el(cb, "small", c.type);
    }
  }

  function list() {
    catalog.replaceChildren();
    const term = foldCase(filter);
    if (!term) {
      catalogMatches = undefined;
    } else if (catalogMatches?.term !== term) {
      catalogMatches = searchCatalog(term);
    }

    const results = catalogMatches;
    catalogSections(catalog, results?.visible ?? data.objects, (group, o) => {
      const cols = (results?.matches ?? index.columnsByObject).get(o.id) ?? [];
      const row = el(group, "div", undefined, "list");
      const object = button(
        row,
        label(o.id),
        (event) => selectResult(event, o.id),
        "entry",
        objectId === o.id && !columnId,
      );
      bindWorkspaceControl(object, JSON.stringify(["catalog", o.id]), [o.id]);
      if (objectId === o.id || term) {
        appendColumns(row, cols);
      }
    });
    if (!catalog.childElementCount) {
      el(catalog, "p", "No matching objects or columns.", "muted");
    }
  }

  list();
  search.oninput = () => {
    filter = search.value;
    list();
  };

  let expanded = objectId;
  let selected = columnId || objectId;
  const entry = (id: string) => workspaceControl(JSON.stringify(["catalog", id]));

  function update() {
    main.replaceChildren();
    const next = columnId || objectId;
    if (search.value !== filter) {
      search.value = filter;
      list();
    } else if (next !== selected) {
      entry(selected)?.setAttribute("aria-pressed", "false");
      if (!filter && expanded !== objectId) {
        const previous = entry(expanded)!;
        previous.parentElement!.replaceChildren(previous);
        appendColumns(entry(objectId)!.parentElement!, index.columnsByObject.get(objectId) ?? []);
      }
      entry(next)?.setAttribute("aria-pressed", "true");
    }
    expanded = objectId;
    selected = next;
  }

  return { main, catalog, update };
}

function explorer(main: HTMLElement) {
  const root = columnId || objectId;
  const visual = tab === tabs[6];
  const selectionHidden = visual && !visibleEndpoint(root);
  const endpointsVisible = (r: Relationship) =>
    visibleEndpoint(r.source) && visibleEndpoint(r.target);

  el(main, "small", columnId ? "Column" : objects.get(objectId)?.kind);
  const heading = el(main, "h2", label(root), "mono");
  heading.tabIndex = -1;
  bindWorkspaceControl(heading, JSON.stringify(["explorer-heading", root]), [root]);

  function exploreHop(id: string) {
    const column = columns.get(id);
    if (catalogMatches) {
      const visible = column
        ? catalogMatches.matches.get(column.objectId)?.includes(column)
        : catalogMatches.matches.has(id);
      if (!visible) {
        filter = "";
      }
    }

    openEndpoint(id);
    const selected = workspaceControl(JSON.stringify(["catalog", id]))!;
    const nextCatalog = selected.closest(".catalog")!;
    const result = selected.getBoundingClientRect();
    const pane = nextCatalog.getBoundingClientRect();
    if (result.bottom > pane.bottom) {
      nextCatalog.scrollTop = result.top - pane.top;
    }

    const nextHeading = workspaceControl(JSON.stringify(["explorer-heading", id]))!;
    nextHeading.focus({ preventScroll: true });
    nextHeading.scrollIntoView({ block: "start", inline: "nearest" });
  }

  if (!columnId) {
    objectDetail(main);
  }

  const tools = el(main, "div", undefined, "tools");
  if (visual && !columnId) {
    objectVisibility(tools);
  }
  function changeDirection(value: string) {
    if (visual) {
      visualDirection = value as typeof visualDirection;
    } else {
      direction = value as Direction;
    }
    selectedPath = undefined;
    draw(true);
  }
  options(
    tools,
    "Direction",
    [
      ...(visual ? [["both", "Both directions"] as [string, string]] : []),
      ["incoming", "Referenced by"],
      ["outgoing", "Depends on"],
    ],
    visual ? visualDirection : direction,
    changeDirection,
  );

  options(
    tools,
    "Depth",
    [
      ["1", "1 hop"],
      ["2", "2 hops"],
    ],
    String(depth),
    (v) => {
      depth = v === "1" ? 1 : 2;
      selectedPath = undefined;
      draw(true);
    },
  );

  const members = [
    objectId,
    ...(index.columnsByObject.get(objectId) ?? []).map((c) => c.id),
    ...data.objects.filter((o) => o.parentId === objectId).map((o) => o.id),
  ];

  function referencePaths(id: string, direction: Direction, limit: 1 | 2) {
    const crossesObjects = (r: Relationship) =>
      endpointObject(r.source).id !== endpointObject(r.target).id;
    if (visual) {
      return index.neighborhood(
        id,
        direction,
        limit,
        (r) => crossesObjects(r) && endpointsVisible(r),
      );
    }
    return index.neighborhood(id, direction, limit).filter((p) => p.some(crossesObjects));
  }

  const selectedDirection = visual ? visualDirection : direction;
  const directions: Direction[] =
    selectedDirection === "both" ? ["incoming", "outgoing"] : [selectedDirection];
  const pathsFor = (direction: Direction) =>
    (columnId ? [root] : members).flatMap((id) => referencePaths(id, direction, depth));
  const neighborhoods = selectionHidden
    ? []
    : directions.map((direction) => ({
        direction,
        paths: pathsFor(direction),
      }));

  const edgeFields = ["id", "source", "target", "kind", "constraintId", "position"] as const;
  const pathKey = (value: Relationship[]) =>
    value.map((edge) => edgeFields.map((field) => edge[field]));

  if (selectedPath) {
    const { direction, hops } = selectedPath;
    const matches = (candidate: Relationship[]) =>
      hops.every((old, i) => {
        const current = candidate[i];
        return current && edgeFields.every((field) => current[field] === old[field]);
      });
    const current = neighborhoods.find((n) => n.direction === direction)?.paths.find(matches);
    selectedPath = current ? { direction, hops: current.slice(0, hops.length) } : undefined;
  }

  const path = selectedPath?.hops ?? [];
  const endpoint = (rel: Relationship, direction: Direction) =>
    direction === "incoming" ? rel.source : rel.target;

  function renderDirection(direction: Direction, paths: Relationship[][]) {
    const selectedHops = selectedPath?.direction === direction ? path : [];
    const same = (a: Relationship[], b: Relationship[]) =>
      a.length === b.length && a.every((r, i) => r.id === b[i]?.id);
    const choose = (value: Relationship[]) => {
      selectedPath = value.length ? { direction, hops: value } : undefined;
      draw(true);
    };

    if (visual) {
      const direct = new Map<Relationship, number>();
      const next: Relationship[][] = [];
      for (const path of paths) {
        if (path.length === 1) {
          direct.set(path[0]!, 50 + direct.size * 48);
        } else {
          next.push(path);
        }
      }
      const context = columnId
        ? members
            .filter((id) => id !== columnId)
            .flatMap((id) => referencePaths(id, direction, 1).map((p) => p[0]!))
        : [];

      if (visualDirection === "both") {
        el(main, "h3", direction === "incoming" ? "Referenced by" : "Depends on");
      }
      if (!paths.length && !context.length) {
        el(main, "p", "No visible " + direction + " reference paths.", "muted");
        return;
      }

      const pan = el(main, "div", undefined, "pan");
      const height = Math.max(145, Math.max(direct.size + context.length, next.length) * 48 + 55);
      const scene = svg(pan, "svg", {
        viewBox: "0 0 850 " + height,
        "aria-label": "Directed neighborhood",
      });

      const defs = svg(scene, "defs", {}),
        arrow = svg(defs, "marker", {
          id: "nh-arrow-" + direction,
          viewBox: "0 0 8 8",
          refX: 7,
          refY: 4,
          markerWidth: 6,
          markerHeight: 6,
          orient: "auto-start-reverse",
        });
      svg(arrow, "path", { d: "M0 0 L8 4 L0 8 Z", fill: "var(--wire)" });
      const wires = svg(scene, "g", {}),
        nodes = svg(scene, "g", {});

      const captions = [
        "Selection",
        direction === "incoming" ? "Direct references" : "Direct dependencies",
        "Second hop",
      ];
      [10, 295, 580].forEach((x, i) => {
        if (i <= depth) {
          svg(nodes, "text", { x, y: 18 }, captions[i]);
        }
      });

      function node(x: number, y: number, id: string, value: Relationship[], inactive = false) {
        const active = !value.length || value.every((r, i) => selectedHops[i]?.id === r.id);
        const g = svgButton(
          nodes,
          label(id),
          () => {
            if (inactive) {
              openEndpoint(id);
              return;
            }
            choose(value);
          },
          inactive || (path.length && !active) ? "dim" : "",
          JSON.stringify([inactive ? "context" : "node", root, direction, id, ...pathKey(value)]),
          [root, id, ...value.flatMap(relationshipEndpoints)],
        );
        svg(g, "rect", {
          x,
          y: y - 16,
          rx: 5,
          width: 244,
          height: 34,
          fill: active ? "var(--active)" : "var(--surface)",
          stroke: active ? "var(--wire)" : "var(--rule)",
        });

        const name = label(id);
        svg(g, "text", { x: x + 9, y: y - 2 }, name.length > 29 ? name.slice(0, 28) + "…" : name);
        svg(
          g,
          "text",
          { x: x + 9, y: y + 11, class: "node-kind" },
          columns.has(id) ? "column" : endpointObject(id).kind,
        );
      }

      function wire(x: number, y: number, toY: number, value: Relationship[]) {
        const start = x + 244,
          end = x + 285,
          mid = (start + end) / 2;
        const d =
          "M" +
          start +
          " " +
          y +
          " C" +
          mid +
          " " +
          y +
          " " +
          mid +
          " " +
          toY +
          " " +
          end +
          " " +
          toY;

        const rel = value[value.length - 1]!;
        const g = svgButton(
          wires,
          label(rel.source) + " " + rel.kind + " " + label(rel.target),
          () => choose(value),
          "",
          JSON.stringify(["wire", root, direction, ...pathKey(value)]),
          [root, ...value.flatMap(relationshipEndpoints)],
        );
        const active = value.every((r, i) => selectedHops[i]?.id === r.id);
        svg(g, "path", {
          d,
          class: "wire" + (active ? " selected" : path.length ? " dim" : ""),
          [direction === "incoming" ? "marker-start" : "marker-end"]:
            "url(#nh-arrow-" + direction + ")",
        });
        svg(g, "path", { d, class: "hit" });
      }

      const rootY = height / 2;
      node(10, rootY, root, []);
      for (const [rel, y] of direct) {
        wire(10, rootY, y, [rel]);
        node(295, y, endpoint(rel, direction), [rel]);
      }
      for (const [i, rel] of context.entries()) {
        node(295, 50 + (i + direct.size) * 48, endpoint(rel, direction), [rel], true);
      }

      for (const [i, p] of next.entries()) {
        const y = 50 + i * 48;
        wire(295, direct.get(p[0]!)!, y, p);
        node(580, y, endpoint(p[1]!, direction), p);
      }
    } else {
      for (const p of paths) {
        const row = el(main, "div", undefined, "path");
        row.classList.toggle("selected", same(selectedHops, p));
        p.forEach((rel, i) => {
          if (i) {
            el(row, "span", direction === "incoming" ? "←" : "→");
          }
          const value = p.slice(0, i + 1);
          const control = button(
            row,
            label(endpoint(rel, direction)),
            (event) =>
              activateWorkspaceControl(control, event.detail === 0, () => choose(value), true),
            "",
            same(selectedHops, value),
          );
          bindWorkspaceControl(control, JSON.stringify(["path", root, direction, pathKey(p), i]), [
            root,
            ...p.flatMap(relationshipEndpoints),
          ]);
        });
      }
    }
    if (!paths.length) {
      el(main, "p", "No " + direction + " reference paths.", "muted");
      const reverse = direction === "incoming" ? "outgoing" : "incoming";
      const count = pathsFor(reverse).length;
      if (count) {
        button(main, `View ${count} ${reverse} path${count === 1 ? "" : "s"}`, () => {
          changeDirection(reverse);
          $<HTMLButtonElement>(".path button").focus();
        });
      }
    } else if (!path.length) {
      el(main, "p", "Select a reference to inspect its evidence.", "muted");
    }
  }

  if (selectionHidden) {
    el(main, "p", "The selection is hidden in diagrams.", "muted");
  }
  for (const { direction, paths } of neighborhoods) {
    renderDirection(direction, paths);
  }

  if (selectedPath) {
    const { direction, hops } = selectedPath;
    el(main, "h3", "Selected path");
    const trail = el(main, "div", label(root), "trail");
    for (const [i, rel] of hops.entries()) {
      const actions = el(main, "div", undefined, "hop-actions");
      actions.tabIndex = -1;
      el(actions, "small", "Hop " + (i + 1));
      const id = endpoint(rel, direction);
      el(trail, "span", direction === "incoming" ? "←" : "→");
      button(trail, `Hop ${i + 1}: ${label(id)}`, () => {
        actions.focus();
        actions.scrollIntoView({ block: "start" });
      });
      const action = button(actions, "Explore " + label(id), () => exploreHop(id), "explore-hop");
      bindWorkspaceControl(
        action,
        JSON.stringify(["explore-hop", root, direction, pathKey(hops), i]),
        [root, ...hops.flatMap(relationshipEndpoints)],
      );
      evidence(main, rel, "hop " + i);
    }
  }

  const definition = index.definition(root);
  const unresolved = data.diagnostics.unresolved.filter((ref) => ref.ownerId === root);
  if (unresolved.length) {
    const section = el(main, "section", undefined, "routine-diagnostics");
    el(section, "h3", "Unresolved references");
    for (const ref of unresolved) {
      el(section, "p", ref.identifier + " · " + ref.reason);
      if (ref.snippet) {
        el(section, "pre", ref.snippet);
      }
      if (ref.candidateIds?.length) {
        el(section, "small", "Candidates: " + ref.candidateIds.map(label).join(", "));
      }
    }
  }

  if (definition) {
    const details = el(main, "details");
    const summary = el(details, "summary", "Captured SQL");
    el(details, "pre", definition.sql);
    disclosures.set(JSON.stringify(["object SQL", root]), {
      details,
      summary,
      endpoints: [root],
      signature: [definition.sql],
    });
  }

  const keyPairs = index.foreignKey(root);
  if (keyPairs.length) {
    el(main, "h3", "Foreign key columns");
    for (const rel of keyPairs) {
      evidence(main, rel, "foreign key");
    }
  }

  const locals = columnId
    ? index
        .columnReferences(columnId)
        .filter((r) => index.owner(r.source) === objectId && index.owner(r.target) === objectId)
    : index.localReferences(objectId);
  if (locals.length) {
    const details = el(main, "details");
    const summary = el(details, "summary", "Same-object details (" + locals.length + ")");
    const occurrenceOffsets: (number | undefined)[] = [];
    for (const r of locals) {
      evidence(details, r, "same object", occurrenceOffsets);
    }
    disclosures.set(JSON.stringify(["same object", root]), {
      details,
      summary,
      endpoints: [root, ...locals.flatMap(relationshipEndpoints)],
      signature: [details.innerHTML, ...locals.map((r) => r.id), ...occurrenceOffsets],
    });
  }
}
