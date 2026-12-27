export default async function interactions({ frame, doc, assert, pick, hostedViewer }) {
  const base = {
    format: "postgres-viz",
    version: 1,
    capturedAt: new Date().toISOString(),
    database: "first",
    schemas: { include: null, exclude: [] },
    objects: [{ id: "t", schema: "public", name: "orders", kind: "table" }],
    columns: [{ id: "c", objectId: "t", name: "total", position: 1, type: "integer" }],
    relationships: [],
    definitions: [],
    evidence: [],
    diagnostics: { warnings: [], unresolved: [] },
  };
  base.objects.push(
    { id: "f", schema: "public", name: "sum_orders", kind: "function" },
    { id: "v", schema: "public", name: "report", kind: "view" },
    { id: "g", schema: "public", name: "archive_orders", kind: "function" },
  );
  base.columns.push({ id: "sibling", objectId: "t", name: "created", type: "date", position: 2 });
  base.relationships.push(
    { id: "r1", source: "f", target: "c", kind: "reads", provenance: "parsed" },
    { id: "r2", source: "v", target: "f", kind: "calls", provenance: "parsed" },
    { id: "r3", source: "g", target: "sibling", kind: "reads", provenance: "parsed" },
  );
  for (const [ownerId, relationshipId, snippet] of [
    ["f", "r1", "SELECT total FROM orders"],
    ["v", "r2", "SELECT sum_orders()"],
  ]) {
    base.definitions.push({ ownerId, sql: snippet });
    base.evidence.push({
      id: "e" + ownerId,
      ownerId,
      relationshipId,
      snippet,
      start: 0,
      end: snippet.length,
      provenance: "parsed",
    });
  }
  await pick(base);
  const headings = (selector) =>
    [...doc.querySelectorAll(selector)].map((h) => h.textContent).join(",");
  assert(headings("aside h3") === "Tables,Views,Functions", "Schema catalog group order");
  const functionsToggle = () => doc.querySelector("input[type=checkbox][value=function]");
  assert(functionsToggle()?.checked, "Functions should be visible by default");
  const schemaCell = () => doc.querySelector('button[aria-label^="public depends on public,"]');
  const schemaCard = () => doc.querySelector(".cards .card");
  const flowFailures = [];
  assert(schemaCell()?.textContent === "3", "Schema dependency count before filtering");
  const matrix = doc.querySelector(".pan table");
  schemaCell().focus();
  schemaCell().click();
  assert(matrix === doc.querySelector(".pan table") && matrix, "Keep schema matrix mounted on selection");
  assert(schemaCell().ariaPressed === "true" && schemaCard().ariaPressed === "false", "Select cell only");
  if (doc.activeElement !== schemaCell()) flowFailures.push("Schema dependency cell lost keyboard focus");
  assert(
    doc.querySelectorAll("aside .entry").length === 3,
    "Schema dependencies before filtering",
  );
  schemaCard().focus();
  schemaCard().click();
  assert(schemaCell().ariaPressed === "false" && schemaCard().ariaPressed === "true", "Select card only");
  if (doc.activeElement !== schemaCard()) flowFailures.push("Schema card lost keyboard focus");
  functionsToggle().click();
  assert(
    headings("aside h3").includes("Functions"),
    "Filtered functions disappeared from details",
  );
  assert(schemaCell()?.textContent === "0", "Schema dependency count after filtering");
  schemaCell().click();
  assert(
    !doc.querySelector("aside .entry") &&
      doc
        .querySelector("aside")
        .textContent.includes("No direct dependencies in this direction."),
    "Schema dependency details still show hidden relationships",
  );
  doc.querySelectorAll("nav button")[1].click();
  assert(
    !doc.querySelector('svg [aria-label="public.sum_orders"]'),
    "Filtered function still on map",
  );
  doc.querySelectorAll("nav button")[6].click();
  assert(
    !doc.querySelector('svg [aria-label="public.sum_orders"]'),
    "Filtered function still in neighborhood",
  );
  assert(headings(".catalog h3").includes("Functions"), "Filtered function missing from catalog");
  functionsToggle().click();
  assert(
    doc.querySelector('svg [aria-label="public.sum_orders"]'),
    "Neighborhood missing routine",
  );
  const openFunction = [...doc.querySelectorAll(".catalog button")].find(
    (b) => b.textContent === "public.sum_orders",
  );
  openFunction.click();
  await pick({
    ...base,
    objects: [...base.objects, { id: "p", schema: "public", name: "dispatch", kind: "procedure" }],
    diagnostics: { warnings: [], unresolved: [
      { ownerId: "p", identifier: "EXECUTE", reason: "missing", snippet: "format('SELECT %I', destination)", candidateIds: ["c"] },
      { ownerId: "f", identifier: "other", reason: "ambiguous", snippet: "other routine SQL" },
    ] },
  });
  for (const view of ["Object explorer", "Visual neighborhood"]) {
    [...doc.querySelectorAll("nav button")].find((b) => b.textContent === view).click();
    [...doc.querySelectorAll(".catalog button")].find((b) => b.textContent === "public.dispatch").click();
    const unresolved = doc.querySelector(".routine-diagnostics");
    assert(unresolved?.textContent.includes("format('SELECT %I', destination)") &&
      unresolved.textContent.includes("public.orders.total") && !unresolved.textContent.includes("other routine SQL"),
      "Selected procedure should show its unresolved SQL and candidates");
  }
  await pick(base);
  doc.querySelectorAll("nav button")[6].click();
  [...doc.querySelectorAll(".catalog button")].find((b) => b.textContent === "public.sum_orders").click();
  const hide = [...doc.querySelectorAll("button")].find(
    (b) => b.textContent === "Hide object from diagrams",
  );
  assert(hide, "Missing per-object visibility control");
  hide.click();
  doc.querySelectorAll("nav button")[1].click();
  assert(
    !doc.querySelector('svg [aria-label="public.sum_orders"]') &&
      doc.querySelector('svg [aria-label="public.archive_orders"]'),
    "Hiding one function affected its sibling",
  );
  [...doc.querySelectorAll("#visibility button")]
    .find((b) => b.textContent === "Show all")
    .click();
  await pick(base);
  const mode = doc.querySelector("#mode");
  for (const value of ["dark", "system", "light"]) {
    mode.value = value;
    mode.dispatchEvent(new Event("change"));
    assert(doc.documentElement.dataset.mode === value, "Appearance mode did not apply");
  }
  for (const title of [
    "Schema overview",
    "Orbital map",
    "Dependency matrix",
    "Arc diagram",
    "Reference index",
    "Object explorer",
    "Visual neighborhood",
  ]) {
    const button = [...doc.querySelectorAll("nav button")].find((el) => el.textContent === title);
    assert(button, title);
    button.click();
    if (title === "Object explorer") {
      assert(
        headings(".catalog h3") === "Tables,Views,Functions",
        "Explorer catalog group order",
      );
    }
    assert(
      doc.querySelector("#workspace").textContent.includes("orders"),
      title + " is missing the object",
    );
  }
  const clickText = (selector, text) =>
    [...doc.querySelectorAll(selector)].find((e) => e.textContent.startsWith(text)).click();
  clickText("button", "total");
  const column = doc.querySelector(".catalog button[aria-pressed='true']");
  const table = column.parentElement.querySelector("button");
  assert(
    column.getBoundingClientRect().left > table.getBoundingClientRect().left,
    "Column should be indented beneath its table",
  );
  assert(
    doc.querySelector('g.dim[aria-label="public.archive_orders"]'),
    "Sibling context was not dimmed",
  );
  doc.querySelector('g[aria-label="public.report"]').dispatchEvent(new MouseEvent("click"));
  assert(doc.querySelectorAll(".proof").length === 2, "Missing SQL for both hops");
  assert(doc.defaultView.getComputedStyle(doc.querySelector(".proof")).borderRadius === "0px", "Evidence cards must have square corners");
  assert(
    doc.querySelector(".proof pre").textContent.includes("SELECT total"),
    "Incorrect first hop",
  );
  const viewToggle = doc.querySelector("#visibility input[value=view]");
  viewToggle.click();
  assert(
    doc.querySelector('svg [aria-label="public.sum_orders"]') &&
      !doc.querySelector('svg [aria-label="public.report"]'),
    "Hiding a second-hop endpoint should retain the direct reference",
  );
  assert(!doc.querySelector("aside > .proof"), "Filtered neighborhood path remains selected");
  viewToggle.click();
  assert(
    doc.querySelector('svg [aria-label="public.report"]') && !doc.querySelector("aside > .proof"),
    "Restoring a kind should show its paths without reselecting them",
  );
  const select = (i, value) => {
    const input = doc.querySelectorAll("aside .tools select")[i];
    input.value = value;
    input.dispatchEvent(new Event("change"));
  };
  select(1, "1");
  assert(
    doc.querySelector('svg [aria-label="public.sum_orders"]') &&
      doc.querySelector('svg g.dim[aria-label="public.archive_orders"]') &&
      !doc.querySelector('svg [aria-label="public.report"]'),
    "One-hop diagram should retain direct references and sibling context only",
  );
  const nav = (n) => doc.querySelectorAll("nav button")[n].click();
  await pick({
    ...base,
    relationships: [
      ...base.relationships,
      { id: "r4", source: "g", target: "c", kind: "reads", provenance: "parsed" },
      { id: "r5", source: "v", target: "g", kind: "calls", provenance: "parsed" },
    ],
  });
  nav(6);
  clickText(".catalog button", "total");
  for (const name of ["sum_orders", "archive_orders"]) {
    const node = doc.querySelector(`svg g:not(.dim)[aria-label="public.${name}"] rect`);
    const wire = doc.querySelector(`svg [aria-label="public.report calls public.${name}"] .wire`);
    assert(
      Math.abs(wire.getPointAtLength(0).y - (node.y.baseVal.value + node.height.baseVal.value / 2)) <= 1,
      "Second hop should start at its own direct reference",
    );
  }
  const positiveOrders = "SELECT balance FROM orders WHERE balance > 0";
  await pick({
    ...base,
    objects: [
      ...base.objects,
      { id: "positive", schema: "public", name: "positive_orders", kind: "view" },
      { id: "shipments", schema: "public", name: "shipments", kind: "table" },
      {
        id: "shipment-key",
        schema: "public",
        name: "order_created_fkey",
        kind: "constraint",
        parentId: "shipments",
      },
    ],
    columns: [
      ...base.columns,
      { id: "balance", objectId: "t", name: "balance", type: "integer", position: 3 },
      {
        id: "order-created",
        objectId: "shipments",
        name: "order_created",
        type: "date",
        position: 1,
      },
    ],
    relationships: [
      ...base.relationships,
      {
        id: "shipment-order",
        source: "order-created",
        target: "sibling",
        kind: "fk",
        provenance: "catalog",
        constraintId: "shipment-key",
        position: 1,
      },
      { id: "generated", source: "balance", target: "c", kind: "default", provenance: "catalog" },
      {
        id: "selects",
        source: "positive",
        target: "balance",
        kind: "selects",
        provenance: "catalog",
      },
    ],
    definitions: [...base.definitions, { ownerId: "positive", sql: positiveOrders }],
    evidence: [
      ...base.evidence,
      {
        id: "ep",
        ownerId: "positive",
        relationshipId: "selects",
        snippet: positiveOrders,
        provenance: "parsed",
      },
    ],
  });
  nav(5);
  const unchangedEntry = doc.querySelector(".catalog button");
  clickText(".catalog button", "total");
  assert(
    unchangedEntry === doc.querySelector(".catalog button"),
    "Selecting a column should retain the mounted catalog",
  );
  const pathTo = (...labels) =>
    [...doc.querySelectorAll(".path")]
      .map((row) => [...row.querySelectorAll("button")])
      .find(
        (row) => row.length === labels.length && row.every((b, i) => b.textContent === labels[i]),
      );
  assert(
    !pathTo("public.orders.balance") &&
      doc.querySelector("aside details summary").textContent === "Same-object details (1)",
    "Direct same-table references should stay in the detail section",
  );
  const mixedPath = pathTo("public.orders.balance", "public.positive_orders");
  assert(mixedPath, "Missing incoming path through a generated column");
  assert(
    !pathTo("public.orders.balance", "public.archive_orders"),
    "A generated column must not inherit references to a sibling",
  );
  mixedPath[1].click();
  assert(
    headings("aside > .proof h3") ===
      "public.orders.balance → public.orders.total,public.positive_orders → public.orders.balance" &&
      doc.querySelector("aside > .proof pre").textContent === positiveOrders,
    "Wrong evidence for incoming path through a generated column",
  );
  clickText(".catalog button", "public.positive_orders");
  select(0, "outgoing");
  assert(
    pathTo("public.orders.balance", "public.orders.total"),
    "Missing outgoing path through a generated column",
  );
  select(1, "1");
  assert(
    pathTo("public.orders.balance") && !pathTo("public.orders.balance", "public.orders.total"),
    "One-hop outgoing query should stop at the generated column",
  );
  nav(6);
  clickText(".catalog button", "public.orders");
  clickText(".catalog button", "total");
  select(1, "2");
  assert(
    !doc.querySelector('svg [aria-label="public.orders.balance"]'),
    "Same-table column hop should stay out of the diagram",
  );
  const contextColumn = doc.querySelector(
    'svg g.dim[aria-label="public.shipments.order_created"]',
  );
  assert(contextColumn, "Missing the column at the other end of the sibling's foreign key");
  contextColumn.dispatchEvent(new MouseEvent("click"));
  assert(
    doc.querySelector("aside h2").textContent === "public.shipments.order_created",
    "Opening a context column should select that column",
  );
  const kinds = [
    "table",
    "foreign",
    "view",
    "matview",
    "function",
    "procedure",
    "index",
    "constraint",
    "trigger",
    "policy",
  ];
  const names = kinds.map((kind) => kind + "_item");
  await pick({
    ...base,
    columns: [
      { id: "table-column", objectId: "table", name: "amount", type: "integer", position: 1 },
    ],
    evidence: [],
    definitions: [],
    objects: kinds.map((kind, i) => ({
      id: kind,
      kind,
      schema: "public",
      name: names[i],
      ...(["index", "constraint", "trigger", "policy"].includes(kind) && { parentId: "table" }),
    })),
    relationships: [
      {
        id: "trigger-call",
        source: "trigger",
        target: "function",
        kind: "executes",
        provenance: "catalog",
      },
      {
        id: "trigger-update-of",
        source: "trigger",
        target: "table-column",
        kind: "update-of",
        provenance: "catalog",
      },
      {
        id: "procedure-call",
        source: "procedure",
        target: "function",
        kind: "calls",
        provenance: "catalog",
      },
    ],
  });
  for (let view = 0; view < 7; view++) {
    nav(view);
    const selector =
      view === 0
        ? "aside .entry"
        : view < 4
          ? "svg g[role=button]"
          : view === 4
            ? ".board .entry"
            : ".catalog .entry";
    const entries = [...doc.querySelectorAll(selector)].map(
      (e) => e.getAttribute("aria-label") || e.textContent,
    );
    for (const name of names) {
      const display = ["trigger_item", "constraint_item", "policy_item"].includes(name)
        ? "table_item." + name
        : name;
      assert(
        entries.some((entry) => entry === display || entry === "public." + display),
        "Missing " + name + " in view " + view,
      );
    }
  }
  assert(
    doc.querySelector("#stats").textContent.includes("2 external object links"),
    "A distinct nested node on the same table must not count as an external object link",
  );
  for (const view of [1, 2, 3]) {
    nav(view);
    assert(
      doc.querySelector('svg [aria-label="public.table_item.trigger_item → public.table_item"]'),
      "A link to a nested object on the same table should stay visible in view " + view,
    );
  }
  const triggerToggle = doc.querySelector("#visibility input[value=trigger]");
  triggerToggle.click();
  assert(
    !doc.querySelector('svg [aria-label="public.table_item.trigger_item → public.table_item"]'),
    "Hiding triggers should also hide links to nested trigger endpoints",
  );
  triggerToggle.click();
  const tableToggle = doc.querySelector("#visibility input[value=table]");
  tableToggle.click();
  assert(
    !doc.querySelector('svg [aria-label="public.table_item.trigger_item → public.table_item"]'),
    "Hiding tables should also hide links to their column endpoints",
  );
  tableToggle.click();
  nav(6);
  clickText(".catalog button", "public.function_item");
  assert(
    doc.querySelector('svg [aria-label="public.table_item.trigger_item"]') &&
      doc.querySelector('svg [aria-label="public.procedure_item"]'),
    "Nested and procedure callers must reach the function",
  );
  for (const checkbox of doc.querySelectorAll("#visibility input")) checkbox.click();
  for (const tab of [1, 4]) {
    nav(tab);
    assert(
      doc.querySelector(".pan").textContent.includes("No visible"),
      "Missing all-hidden empty state on tab " + tab,
    );
  }
  nav(5);
  assert(
    doc.querySelector("#workspace aside").textContent.includes("public.procedure_item"),
    "Detailed paths must survive filters",
  );
  await pick({
    ...base,
    database: "replacement",
    objects: [{ id: "other", schema: "billing", name: "payments", kind: "table" }],
    columns: [],
    relationships: [],
    evidence: [],
    definitions: [],
  });
  assert(
    doc.querySelector("nav [aria-current]").textContent === "Schema overview",
    "File replacement retained view",
  );
  assert(
    !doc.body.textContent.includes("orders") && !doc.querySelector(".proof"),
    "Stale file evidence or selection",
  );
  const empty = {
    ...base,
    database: "empty",
    objects: [],
    columns: [],
    relationships: [],
    definitions: [],
    evidence: [],
  };
  await pick(empty);
  assert(!doc.body.textContent.includes("orders"), "Previous selection survived replacement");
  assert(doc.querySelector("h1").textContent === "empty", "Empty capture did not load");
  await pick({ ...base, version: 99 });
  assert(doc.querySelector("[role=alert]").textContent, "Missing actionable load error");
  await pick(base);
  nav(4);
  clickText(".board button", "→ public.sum_orders");
  assert(doc.querySelector("aside .proof"), "Reference selection did not open evidence");
  const explorerNav = doc.querySelectorAll("nav button")[5];
  explorerNav.focus();
  explorerNav.click();
  assert(
    doc.activeElement === explorerNav && explorerNav.getAttribute("aria-current") === "page",
    "Changing views should retain focus on the navigation button",
  );
  const search = doc.querySelector("input[type=search]");
  for (const term of ["TOTAL", "PUBLIC.ORDERS.TOTAL"]) {
    search.value = term;
    search.dispatchEvent(new Event("input"));
    assert(
      [...doc.querySelectorAll(".catalog button")]
        .map((b) => b.firstChild.textContent)
        .join(",") === "public.orders,total",
      `Search for ${term} should show only the matching column and its owner`,
    );
  }
  clickText(".catalog button", "total");
  assert(
    doc.querySelector("aside h2").textContent === "public.orders.total",
    "Wrong search result opened",
  );
  nav(4);
  assert(
    doc.querySelector("aside h2").textContent === "public.orders" &&
      !doc.querySelector("aside .proof"),
    "Selecting a column should clear the previous map relationship",
  );
  for (const [snapshot, message] of /** @type {const} */ ([
    [{ ...base, objects: [{ ...base.objects[0], name: { toString: null } }] }, "invalid name"],
    [{ ...base, version: { toString: null } }, "version must be a number"],
    [{ ...base, evidence: [{ ...base.evidence[0], end: 999999 }] }, "invalid evidence range"],
    [
      {
        ...base,
        diagnostics: {
          warnings: [],
          unresolved: [
            {
              ownerId: "f",
              identifier: "x",
              reason: "unknown",
              snippet: "x",
              candidateIds: [{ toString: null }],
            },
          ],
        },
      },
      "candidateIds must be a string array",
    ],
  ])) {
    await pick(snapshot);
    assert(
      doc.querySelector("[role=alert]").textContent === "Invalid snapshot: " + message,
      "Malformed snapshot should report " + message,
    );
  }
  await pick({
    ...base,
    objects: [
      ...base.objects,
      { id: "key", name: "orders_fk", schema: "public", kind: "constraint", parentId: "t" },
    ],
    relationships: [["sibling", 2], ["c", 1]].map(([id, position]) => ({
      id: "fk" + position,
      source: id,
      target: id,
      kind: "fk",
      provenance: "catalog",
      constraintId: "key",
      position,
    })),
    evidence: [],
  });
  nav(5);
  clickText(".catalog button", "public.orders.orders_fk");
  assert(
    headings("aside > .proof h3") ===
      "public.orders.total → public.orders.total,public.orders.created → public.orders.created",
    "Foreign key columns should be shown in constraint position order",
  );
  const checkDetail = "CHECK (total >= 0)";
  await pick({
    ...base,
    objects: [
      ...base.objects,
      {
        id: "check",
        name: "orders_total_check",
        schema: "public",
        kind: "constraint",
        parentId: "t",
        detail: checkDetail,
      },
    ],
  });
  nav(5);
  clickText(".catalog button", "public.orders.orders_total_check");
  assert(
    headings("aside pre") === checkDetail,
    "Constraint details should show captured CHECK SQL",
  );
  const viewer = await hostedViewer(1200, 1200);
  const { host, hw, hd, publish } = viewer;
  publish(base);
  [...hd.querySelectorAll("nav button")].find((b) => b.textContent === "Object explorer").click();
  [...hd.querySelectorAll("button")].find((b) => b.textContent.startsWith("total")).click();
  const hostNav = hd.querySelectorAll("nav button")[1];
  host.focus();
  hostNav.focus();
  assert(hd.activeElement === hostNav, "Hosted navigation should take focus before refresh");
  const renamed = { ...base, columns: [{ ...base.columns[0], name: "amount" }, base.columns[1]] };
  publish(renamed);
  assert(hd.activeElement === hostNav, "Hosted refresh should retain focused navigation");
  assert(
    hd.querySelector("aside h2").textContent === "public.orders",
    "Reused column ID transferred selection to another column",
  );
  const activeSearch = () => hd.querySelector("input[type=search]");
  activeSearch().focus();
  assert(hd.execCommand("insertText", false, "ordXXs"), "Search input should accept typing");
  activeSearch().setSelectionRange(3, 5, "backward");
  publish(renamed);
  assert(
    hd.activeElement === activeSearch() && activeSearch().value === "ordXXs" &&
      activeSearch().selectionStart === 3 && activeSearch().selectionEnd === 5 &&
      activeSearch().selectionDirection === "backward",
    "Hosted refresh should preserve focused Explorer search and its text selection",
  );
  assert(
    hd.execCommand("insertText", false, "er") && activeSearch().value === "orders" &&
      hd.querySelector(".catalog button")?.textContent === "public.orders",
    "Typing after hosted refresh should replace the selected text and update the catalog",
  );
  hostNav.focus();
  publish(renamed);
  assert(hd.activeElement === hostNav, "Refreshing a populated Explorer search should retain navigation focus");
  const changed = structuredClone(renamed);
  changed.columns[0].name = 'price."Net"';
  publish(changed);
  assert(
    hd.querySelector(".catalog-column")?.firstChild.textContent === 'price."Net"',
    "A preserved search must show the replacement snapshot's columns",
  );
  for (const term of ['price."Net"', 'orders."price.""net"""', 'lic.orders."price.', '.""net']) {
    activeSearch().value = term;
    activeSearch().dispatchEvent(new hw.Event("input"));
    assert(
      hd.querySelector(".catalog-column")?.firstChild.textContent === 'price."Net"',
      "Missing quoted column for " + term,
    );
  }
  publish(renamed);
  assert(!hd.querySelector(".catalog-column"), "A replaced column must leave search results");
  activeSearch().value = "";
  activeSearch().dispatchEvent(new hw.Event("input"));
  [...hd.querySelectorAll(".catalog button")].find((b) => b.textContent.startsWith("amount")).click();
  publish(renamed);
  assert(hd.querySelector("aside h2").textContent === "public.orders.amount",
    "Identical column identity lost selection");
  [...hd.querySelectorAll(".path button")].find((b) => b.textContent === "public.report").click();
  publish({
    ...renamed,
    relationships: [
      { ...base.relationships[0], provenance: "catalog" },
      ...base.relationships.slice(1),
    ],
    evidence: [{ ...base.evidence[0], id: "ef-current" }, base.evidence[1]],
  });
  assert(
    hd.querySelectorAll("aside > .proof").length === 2 &&
      hd.querySelector("aside > .proof small").textContent === "catalog · reads",
    "Hosted refresh should retain both path hops with current provenance",
  );
  [...hd.querySelectorAll(".proof button")]
    .find((b) => b.textContent === "Open SQL in editor")
    .click();
  assert(
    hw.lastMessage.type === "openEvidence" &&
      hw.lastMessage.evidenceId === "ef-current" &&
      hw.lastMessage.revision === viewer.revision,
    "Host request should identify the displayed evidence and snapshot revision",
  );
  publish({
    ...renamed,
    relationships: base.relationships.map((r) => (r.id === "r2" ? { ...r, source: "g" } : r)),
    evidence: [base.evidence[0]],
  });
  assert(
    !hd.querySelector("aside > .proof"),
    "Reusing a hop ID for another source retained path evidence",
  );
  hd.querySelectorAll("nav button")[1].click();
  const inspect = hd.querySelector("#workspace select");
  inspect.value = "f";
  inspect.dispatchEvent(new Event("change"));
  [...hd.querySelectorAll("aside button")]
    .find((b) => b.textContent === "Hide object from diagrams")
    .click();
  hd.querySelector("#visibility input[value=view]").click();
  const hostNode = (name) => hd.querySelector('svg [aria-label="public.' + name + '"]');
  const hostVisibility = () => hd.querySelector("#visibility summary").textContent;
  const tableVisibility = () => hd.querySelector('#visibility input[value="table"]');
  const focusTableVisibility = () => {
    tableVisibility().focus();
    assert(hd.activeElement === tableVisibility(), "Table visibility checkbox should take focus");
  };
  hd.querySelector("#visibility summary").click();
  focusTableVisibility();
  publish(base);
  assert(
    hd.activeElement === tableVisibility(),
    "Hosted refresh should retain focused table visibility checkbox",
  );
  assert(
    hd.querySelector("aside h2").textContent === "public.sum_orders",
    "Hosted refresh should preserve a selected object other than the first",
  );
  assert(
    !hostNode("sum_orders") &&
      !hostNode("report") &&
      hostNode("archive_orders") &&
      hostVisibility().includes("1 individually hidden"),
    "Hosted refresh should preserve object and kind visibility",
  );
  const replacement = { ...base.objects.find((o) => o.id === "f"), name: "new_routine" };
  const otherSchema = { id: "elsewhere", schema: "other", name: "first", kind: "table" };
  publish({ ...base, objects: [otherSchema, ...base.objects] });
  publish({ ...base, objects: [replacement, otherSchema, ...base.objects.filter((o) => o.id !== "f")] });
  assert(hd.querySelector("aside h2").textContent === "public.orders" &&
    hostNode("new_routine") && !hostNode("report") && !hostVisibility().includes("individually hidden"),
    "Reused ID should fall back to a surviving object in the same schema and reset visibility");
  const owners = [
    { id: "p", schema: "public", name: "tenant", kind: "policy", parentId: "t" },
    { id: "alt", schema: "public", name: "archive", kind: "table" },
  ];
  publish({ ...base, objects: [...base.objects, ...owners] });
  hd.querySelectorAll("nav button")[5].click();
  [...hd.querySelectorAll(".catalog button")]
    .find((b) => b.textContent === "public.orders.tenant").click();
  publish({ ...base, objects: [...base.objects, { ...owners[0], parentId: "alt" }, owners[1]] });
  assert(hd.querySelector("aside h2").textContent === "public.orders",
    "Reparented policy retained its selection");
  hd.querySelectorAll("nav button")[1].click();
  publish({
    ...base,
    objects: base.objects.filter((o) => o.id !== "f"),
    relationships: base.relationships.filter((r) => r.id === "r3"),
    definitions: base.definitions.filter((d) => d.ownerId !== "f"),
    evidence: [],
  });
  assert(
    hostVisibility() === "Diagram visibility (2 of 3 types)" && !hostNode("report"),
    "Hosted refresh should remove absent IDs from the hidden objects",
  );
  publish(base);
  assert(
    hostNode("sum_orders") && !hostNode("report"),
    "An object that reappears in a later capture should be visible",
  );
  const selectPair = () =>
    hd
      .querySelector('svg [aria-label="public.sum_orders → public.orders"]')
      .dispatchEvent(new MouseEvent("click"));
  selectPair();
  publish({
    ...base,
    relationships: [
      { ...base.relationships[0], target: "sibling" },
      ...base.relationships.slice(1),
    ],
    evidence: [],
  });
  assert(
    hd.querySelector("aside > .proof h3")?.textContent ===
      "public.sum_orders → public.orders.created" && !hd.querySelector("aside > .proof button"),
    "Hosted refresh should resolve a selected object pair to its current relationships and evidence",
  );
  publish({
    ...base,
    objects: base.objects.map((o) => (o.id === "f" ? { ...o, name: "unrelated" } : o)),
  });
  assert(
    !hd.querySelector("aside > .proof"),
    "Reusing an object ID retained unrelated pair evidence",
  );
  publish(base);
  selectPair();
  publish({ ...base, relationships: base.relationships.slice(1), evidence: [base.evidence[1]] });
  assert(!hd.querySelector("aside > .proof"), "A removed directed pair retained evidence");
  publish(base);
  selectPair();
  focusTableVisibility();
  publish(base, false);
  assert(hd.activeElement !== tableVisibility(), "An explicitly fresh load retained visibility checkbox focus");
  hd.querySelectorAll("nav button")[1].click();
  assert(!hd.querySelector("aside > .proof"), "An explicitly fresh load retained pair evidence");
  selectPair();
  focusTableVisibility();
  publish({ ...base, database: "another database" });
  assert(hd.activeElement !== tableVisibility(), "A different database inherited visibility checkbox focus");
  hd.querySelectorAll("nav button")[1].click();
  assert(!hd.querySelector("aside > .proof"), "A different database inherited pair evidence");
  const reciprocal = {
    ...base,
    objects: [
      { id: "a", schema: "alpha", name: "even", kind: "function" },
      { id: "b", schema: "beta", name: "odd", kind: "function" },
    ],
    columns: [],
    relationships: [
      { id: "ab", source: "a", target: "b", kind: "calls", provenance: "parsed" },
      { id: "ba", source: "b", target: "a", kind: "calls", provenance: "parsed" },
    ],
    definitions: [],
    evidence: [],
  };
  focusTableVisibility();
  publish({ ...reciprocal, database: "another database" });
  assert(
    !tableVisibility() && !hd.activeElement.matches("#visibility input"),
    "Removing a focused checkbox kind should leave the remaining checkboxes unfocused",
  );
  publish(reciprocal, false);
  const selectSchemaPair = () =>
    hd.querySelector('[aria-label="alpha depends on beta, 1 links"]').click();
  const hostedHeading = () => hd.querySelector("aside h2").textContent;
  selectSchemaPair();
  publish(reciprocal);
  assert(hostedHeading() === "alpha → beta", "Visible schema dependency should survive refresh");
  publish({ ...reciprocal, relationships: reciprocal.relationships.slice(1) });
  assert(hostedHeading() === "alpha", "Removed schema dependency should reset on refresh");
  publish(reciprocal);
  selectSchemaPair();
  hd.querySelector("#visibility input[value=function]").click();
  publish(reciprocal);
  assert(hostedHeading() === "alpha", "Hidden schema dependency should reset on refresh");
  const other = { ...reciprocal.objects[0], id: "c", name: "other" };
  const schemas = { ...reciprocal, objects: [...reciprocal.objects, other], relationships: [] };
  const emptySchemaCell = () => hd.querySelector('[aria-label="alpha depends on beta, 0 links"]');
  for (const removed of ["alpha", "beta"]) {
    publish(schemas, false);
    emptySchemaCell().click();
    publish(schemas);
    assert(
      hostedHeading() === "alpha → beta" &&
        emptySchemaCell().getAttribute("aria-pressed") === "true",
      "Empty schema dependency should survive an identical refresh",
    );
    publish({ ...schemas, objects: schemas.objects.filter((o) => o.schema !== removed) });
    assert(
      hostedHeading() === (removed === "alpha" ? "beta" : "alpha") && !emptySchemaCell(),
      "Empty schema dependency should reset after removing " + removed,
    );
  }
  publish(schemas, false);
  emptySchemaCell().click();
  publish({ ...schemas, relationships: reciprocal.relationships });
  assert(
    hd.querySelector('[aria-label="alpha depends on beta, 1 links"]')
      ?.getAttribute("aria-pressed") === "true",
    "Empty schema dependency should stay selected when it gains a link",
  );
  publish(schemas);
  assert(
    hostedHeading() === "alpha",
    "A newly populated schema dependency should reset after losing its link",
  );
  const partiallyFiltered = {
    ...reciprocal,
    objects: [
      ...reciprocal.objects,
      { ...other, kind: "table" },
      { ...other, id: "d", schema: "beta", kind: "table" },
    ],
  };
  publish(partiallyFiltered, false);
  selectSchemaPair();
  hd.querySelector("#visibility input[value=function]").click();
  publish(partiallyFiltered);
  assert(
    hostedHeading() === "alpha" && emptySchemaCell()?.getAttribute("aria-pressed") === "false",
    "A populated schema dependency should reset when its link is hidden and both schemas stay visible",
  );
  publish(schemas, false);
  [...hd.querySelectorAll(".card")].find((card) => card.querySelector("strong").textContent === "beta").click();
  publish({ ...schemas, objects: schemas.objects.slice(1) });
  assert(hostedHeading() === "beta", "Surviving schema card selection should survive refresh");
  publish({ ...schemas, objects: [other] });
  assert(hostedHeading() === "alpha", "Removed schema card selection should reset on refresh");
  publish(reciprocal, false);
  hd.querySelectorAll("nav button")[1].click();
  for (const direction of ["alpha.even → beta.odd", "beta.odd → alpha.even"]) {
    const line = hd.querySelector(`svg [aria-label="${direction}"] .hit`);
    const point = line.getPointAtLength(line.getTotalLength() * 0.4);
    const { x, y } = new DOMPoint(point.x, point.y).matrixTransform(line.getScreenCTM());
    const target = hd.elementFromPoint(x, y);
    assert(
      target?.closest("[role=button]")?.getAttribute("aria-label") === direction,
      "Reciprocal orbital hit target should select " + direction,
    );
    target?.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    assert(
      hostedHeading() === direction,
      "Orbital click should show the directed dependency " + direction,
    );
  }
  for (const [tab, key, name] of [
    [1, "Enter", "beta.odd"],
    [1, " ", "alpha.even → beta.odd"],
    [2, "Enter", "alpha.even"],
    [3, " ", "beta.odd → alpha.even"],
  ]) {
    hd.querySelectorAll("nav button")[tab].click();
    const mark = () => hd.querySelector(`.pan svg [aria-label="${name}"]`);
    mark().focus();
    mark().dispatchEvent(new hw.KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }));
    assert(
      hostedHeading() === name && hd.activeElement === mark(),
      "Keyboard activation should keep focus on the selected map mark " + name,
    );
  }
  const pointerMark = hd.querySelector('.pan svg [aria-label="beta.odd"]');
  pointerMark.focus();
  pointerMark.dispatchEvent(new hw.MouseEvent("click", { bubbles: true, detail: 1 }));
  assert(
    hostedHeading() === "beta.odd" && !hd.activeElement.closest(".pan"),
    "Pointer activation should select an object without restoring map focus",
  );
  hd.querySelectorAll("nav button")[2].click();
  const matrixCells = () => hd.querySelectorAll('.pan svg [aria-label*=" → "]');
  const firstCell = matrixCells()[0];
  firstCell.focus();
  firstCell.dispatchEvent(new hw.KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
  assert(
    hd.activeElement === firstCell && matrixCells()[0] === firstCell,
    "Matrix selection should preserve focus and keyboard order",
  );
  hd.querySelectorAll("nav button")[4].click();
  const indexEntry = () =>
    [...hd.querySelectorAll(".board button")].find((b) => b.textContent === "→ beta.odd");
  indexEntry().focus();
  indexEntry().click();
  assert(
    hostedHeading() === "alpha.even → beta.odd" && hd.activeElement === indexEntry(),
    "Keyboard activation should keep focus on the selected Reference index link",
  );
  const matrixSnapshot = {
    ...reciprocal,
    objects: Array.from({ length: 100 }, (_, i) => ({
      id: "table-" + i,
      schema: "public",
      name: "table_" + i,
      kind: "table",
    })),
    relationships: [
      { id: "last-pair", source: "table-98", target: "table-99", kind: "reads", provenance: "parsed" },
    ],
  };
  publish(matrixSnapshot, false);
  hd.querySelectorAll("nav button")[2].click();
  const matrixPanel = () => hd.querySelector(".pan");
  assert(
    matrixPanel().scrollWidth > matrixPanel().clientWidth,
    "Large matrix should start wider than its panel",
  );
  const scrollMatrixToEnd = () => {
    const panel = matrixPanel();
    panel.scrollTo(panel.scrollWidth, panel.scrollHeight);
  };
  scrollMatrixToEnd();
  const { scrollLeft, scrollTop } = matrixPanel();
  assert(scrollLeft > 0 && scrollTop > 0, "Large matrix should scroll on both axes");
  const lastPair = "public.table_98 → public.table_99";
  const cell = matrixPanel().querySelector(`[aria-label="${lastPair}"] rect`);
  const { x, y, width, height } = cell.getBoundingClientRect();
  const target = hd.elementFromPoint(x + width / 2, y + height / 2);
  assert(target === cell, "Scrolled matrix cell should be under the pointer");
  target.dispatchEvent(new hw.MouseEvent("click", { bubbles: true, detail: 1 }));
  assert(hostedHeading() === lastPair, "Pointer selection should open the matrix cell's dependency");
  assert(
    matrixPanel().scrollLeft === scrollLeft && matrixPanel().scrollTop === scrollTop,
    "Matrix cell selection should preserve scroll on both axes",
  );
  const viewportFailures = [];
  const checkViewport = (test, message) => {
    if (!test) viewportFailures.push(message);
  };
  const matrixCell = (label) => matrixPanel().querySelector(`[aria-label="${label}"]`);
  matrixCell(lastPair).focus({ preventScroll: true });
  publish(matrixSnapshot);
  checkViewport(
    matrixPanel().scrollLeft === scrollLeft && matrixPanel().scrollTop === scrollTop &&
      hd.activeElement === matrixCell(lastPair) && hostedHeading() === lastPair,
    "Matrix refresh should preserve both scroll axes, pair selection and cell focus",
  );
  const renamedPair = "public.table_98 → public.table_renamed";
  matrixCell(lastPair).focus({ preventScroll: true });
  publish({
    ...matrixSnapshot,
    objects: matrixSnapshot.objects.map((o) =>
      o.id === "table-99" ? { ...o, name: "table_renamed" } : o),
  });
  checkViewport(
    hd.activeElement !== matrixCell(renamedPair) && !hd.querySelector("aside > .proof"),
    "Matrix refresh should drop a focused pair when its endpoint ID was reused",
  );
  publish(matrixSnapshot);
  hd.querySelectorAll("nav button")[3].click();
  hd.querySelectorAll("nav button")[2].click();
  assert(
    matrixPanel().scrollLeft === 0 && matrixPanel().scrollTop === 0,
    "Returning to the matrix tab should start at its origin",
  );
  scrollMatrixToEnd();
  const zoomButton = (label) =>
    [...hd.querySelectorAll("button")].find((b) => b.textContent === label);
  const matrixBeforeFit = matrixPanel().querySelector("svg");
  zoomButton("Fit").focus();
  zoomButton("Fit").click();
  assert(matrixPanel().querySelector("svg") === matrixBeforeFit, "Fit should reuse the matrix");
  assert(hd.activeElement === zoomButton("Fit"), "Keyboard Fit should keep focus");
  const fitted = matrixPanel();
  const dimensions = fitted.querySelector("svg").getBoundingClientRect();
  assert(
    dimensions.width <= fitted.clientWidth &&
      dimensions.height <= Math.ceil(parseFloat(hw.getComputedStyle(fitted).maxHeight)) &&
      fitted.scrollLeft === 0 && fitted.scrollTop === 0,
    "Fit should show the whole dependency matrix within the panel",
  );
  host.height = "650";
  const resized = fitted.querySelector("svg").getBoundingClientRect();
  assert(
    resized.height < dimensions.height &&
      resized.height <= Math.ceil(parseFloat(hw.getComputedStyle(fitted).maxHeight)),
    "Fitted matrix should stay within the panel when its height shrinks",
  );
  zoomButton("Zoom in").click();
  assert(
    matrixPanel().querySelector("svg").getBoundingClientRect().width > resized.width,
    "Zoom in should enlarge the fitted matrix",
  );
  host.height = "1200";
  const longName = "monthly_customer_refund_adjustment_reconciliation_audit_entries";
  const unicode = {
    ...reciprocal,
    objects: [
      { id: "a", schema: "public", name: longName, kind: "view" },
      { id: "b", schema: "public", name: "Straße", kind: "table" },
      { id: "uppercase-cherokee", schema: "public", name: "ᎠᏰ", kind: "table" },
      { id: "lowercase-cherokee", schema: "public", name: "ꭱᏹ", kind: "table" },
      { id: "quoted", schema: "public", name: 'A"B', kind: "table" },
    ],
    columns: [
      { id: "i", objectId: "b", name: "ıd", position: 1, type: "text" },
      { id: "sig", objectId: "a", name: "ΟΣ", position: 1, type: "text" },
      { id: "lig", objectId: "a", name: "eﬃcient", position: 2, type: "text" },
      { id: "child", objectId: "quoted", name: "c", position: 1, type: "text" },
    ],
    relationships: [{ id: "ab", source: "a", target: "b", kind: "reads", provenance: "parsed" }],
  };
  publish(unicode, false);
  for (const [tab, labelCount] of [[1, 1], [2, 2], [3, 1]]) {
    hd.querySelectorAll("nav button")[tab].click();
    zoomButton("Fit").click();
    const svg = hd.querySelector(".pan svg");
    const { left, right, top, bottom } = svg.getBoundingClientRect();
    const labels = [...svg.querySelectorAll("text")].filter((label) => label.textContent === longName);
    assert(labels.length === labelCount, "Long map labels should render in full");
    for (const label of labels) {
      const rect = label.getBoundingClientRect();
      assert(
        rect.left >= left - 0.5 && rect.right <= right + 0.5 &&
          rect.top >= top - 0.5 && rect.bottom <= bottom + 0.5,
        svg.getAttribute("aria-label") + " Fit should contain the entire label",
      );
    }
    const link = svg.querySelector('[aria-label*=" → "]');
    const hit = link.querySelector(tab === 2 ? "rect" : ".hit");
    let point;
    if (tab === 2) {
      const { x, y, width, height } = hit.getBBox();
      point = { x: x + width / 2, y: y + height / 2 };
    } else {
      point = hit.getPointAtLength(hit.getTotalLength() / 2);
    }
    const { x, y } = new DOMPoint(point.x, point.y).matrixTransform(hit.getScreenCTM());
    assert(
      hd.elementFromPoint(x, y)?.closest('[role="button"]') === link,
      svg.getAttribute("aria-label") + " Fit should keep dependency hit targets selectable",
    );
  }
  hd.querySelectorAll("nav button")[5].click();
  const hostedSearch = () => hd.querySelector("input[type=search]");
  const catalogButtons = () => [...hd.querySelectorAll(".catalog button")];
  for (const [term, expected] of [
    ["STRASSE", ['public."Straße"', "ıd"]],
    ['a"b', ['public."A""B"', "c"]],
    ['public."A""B"', ['public."A""B"', "c"]],
    ["οσ", ["public." + longName, "ΟΣ"]],
    ["EFFICIENT", ["public." + longName, "eﬃcient"]],
    ["ꭰ", ['public."ᎠᏰ"']],
    ["ᏸ", ['public."ᎠᏰ"']],
    ["Ꭱ", ['public."ꭱᏹ"']],
    ["Ᏹ", ['public."ꭱᏹ"']],
    ["ID", []],
    [".*", []],
  ]) {
    hostedSearch().value = term;
    hostedSearch().dispatchEvent(new Event("input"));
    assert(
      catalogButtons().map((button) => button.firstChild.textContent).join(",") === expected.join(","),
      "Explorer should search Unicode case-folded labels literally for " + term,
    );
  }
  hostedSearch().value = "";
  hostedSearch().dispatchEvent(new Event("input"));
  hd.dispatchEvent(new hw.KeyboardEvent("keydown", { key: "k", ctrlKey: true }));
  const commandSearch = hd.querySelector("dialog[open] input");
  for (const term of ['a"b', 'public."A""B"']) {
    commandSearch.value = term;
    commandSearch.dispatchEvent(new Event("input"));
    assert(
      [...hd.querySelectorAll("dialog button")].map(b => b.textContent).join(",") ===
        'public."A""B",public."A""B".c',
      "Palette should find the table and column for " + term,
    );
  }
  commandSearch.closest("dialog").close();
  for (const [name, selection] of [['public."Straße"', 'public."Straße"'], ["ıd", 'public."Straße"."ıd"']]) {
    const button = catalogButtons().find((b) => b.firstChild.textContent === name);
    button.focus();
    button.click();
    assert(hostedHeading() === selection, "Focused Explorer result should open " + selection);
    assert(
      hd.activeElement === hd.querySelector('.catalog [aria-pressed="true"]'),
      "Explorer should keep focus on the activated result after redrawing",
    );
  }
  const pointerResult = catalogButtons().find((b) => b.textContent === "public." + longName);
  pointerResult.focus();
  pointerResult.dispatchEvent(new MouseEvent("click", { detail: 1 }));
  assert(hostedHeading() === "public." + longName, "Pointer activation should still select an object");
  assert(!hd.activeElement.closest(".catalog"), "Pointer activation should not move focus into the catalog");
  const parallelPaths = {
    ...reciprocal,
    objects: ["a", "b", "c"].map((id) => ({ id, schema: "public", name: id, kind: "table" })),
    relationships: [
      { id: "ab-reads", source: "a", target: "b", kind: "reads", provenance: "parsed" },
      { id: "ab-depends", source: "a", target: "b", kind: "depends-on", provenance: "catalog" },
      { id: "bc", source: "b", target: "c", kind: "reads", provenance: "parsed" },
    ],
  };
  publish(parallelPaths, false);
  const lostFocus = [];
  function chooseFocusedOption(label, value) {
    const chooser = () =>
      [...hd.querySelectorAll(".tools label")]
        .find((l) => l.firstChild.textContent.trim() === label)
        .querySelector("select");
    const select = chooser();
    select.focus();
    select.value = value;
    select.dispatchEvent(new hw.Event("change", { bubbles: true }));
    assert(chooser().value === value, label + " should change to " + value);
    if (hd.activeElement !== chooser())
      lostFocus.push(label + " in " + hd.querySelector("[aria-current=page]").textContent);
  }
  hd.querySelectorAll("nav button")[1].click();
  chooseFocusedOption("Inspect object", "b");
  assert(hostedHeading() === "public.b", "Inspect object should open the selected object");
  publish(parallelPaths, false);
  for (const [tab, depth] of [[5, "1"], [6, "2"]]) {
    hd.querySelectorAll("nav button")[tab].click();
    chooseFocusedOption("Direction", "outgoing");
    chooseFocusedOption("Depth", depth);
  }
  const marks = (name) => [...hd.querySelectorAll(`svg [aria-label="${name}"]`)];
  for (const [name, key] of [["public.c", "Enter"], ["public.b reads public.c", " "]]) {
    assert(marks(name).length === 2, "Fixture should render two distinct controls for " + name);
    const mark = marks(name)[1];
    mark.focus();
    mark.dispatchEvent(new hw.KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }));
    assert(
      hd.querySelector(".proof small")?.textContent === "catalog · depends-on" &&
        hd.querySelectorAll(".proof").length === 2,
      "Neighborhood keyboard activation should show the second two-hop path for " + name,
    );
    if (hd.activeElement !== marks(name)[1]) lostFocus.push(name);
  }
  const pointerNeighborhood = marks("public.c")[0];
  pointerNeighborhood.focus();
  pointerNeighborhood.dispatchEvent(new hw.MouseEvent("click", { bubbles: true, detail: 1 }));
  assert(
    hd.querySelector(".proof small")?.textContent === "parsed · reads" &&
      !hd.activeElement.closest(".pan"),
    "Neighborhood pointer activation should select its own path without restoring focus",
  );
  assert(!lostFocus.length, "Focus should survive redraw for " + lostFocus.join(", "));
  const firstOccurrence = base.evidence[0];
  const secondOccurrence = { ...firstOccurrence, id: "ef-second", snippet: "", start: 7, end: 12 };
  const definitionsSnapshot = {
    ...base,
    evidence: [firstOccurrence, secondOccurrence, base.evidence[1]],
  };
  const inspectDefinitions = () => {
    hd.querySelectorAll("nav button")[5].click();
    catalogButtons().find((b) => b.textContent.startsWith("total")).click();
    hd.querySelector("aside .path button").click();
  };
  const disclosures = () => [...hd.querySelectorAll("aside > .proof details")];
  const showFirstOccurrence = () => {
    const [first, second] = disclosures();
    assert(!first.open && second.open, "Definition occurrences should start with their respective defaults");
    first.querySelector("summary").click();
    second.querySelector("summary").click();
    first.querySelector("summary").focus();
  };
  publish(definitionsSnapshot, false);
  inspectDefinitions();
  showFirstOccurrence();
  publish(definitionsSnapshot);
  checkViewport(
    disclosures()[0].open && !disclosures()[1].open &&
      hd.activeElement === disclosures()[0].querySelector("summary"),
    "Identical hosted refresh should preserve explicitly opened and closed definitions and summary focus",
  );
  const reorderedDefinitions = {
    ...definitionsSnapshot,
    evidence: [secondOccurrence, firstOccurrence, base.evidence[1]],
  };
  publish(reorderedDefinitions);
  checkViewport(
    disclosures()[1]?.open && !disclosures()[0].open &&
      hd.activeElement === disclosures()[1].querySelector("summary"),
    "Hosted refresh should preserve each unchanged occurrence's disclosure and focus after reordering",
  );
  for (const [snapshot, change] of /** @type {const} */ ([
    [{ ...definitionsSnapshot, evidence: [secondOccurrence, base.evidence[1]] }, "removes an occurrence"],
    [{
      ...definitionsSnapshot,
      evidence: [{ ...firstOccurrence, end: firstOccurrence.end - 1 }, secondOccurrence, base.evidence[1]],
    }, "changes an occurrence range"],
    [{
      ...definitionsSnapshot,
      definitions: [{ ...base.definitions[0], sql: base.definitions[0].sql + ";" }, base.definitions[1]],
    }, "changes the definition"],
    [{
      ...definitionsSnapshot,
      objects: base.objects.map((o) => o.id === "f" ? { ...o, name: "new_routine" } : o),
    }, "reuses a relationship endpoint"],
  ])) {
    publish(definitionsSnapshot, false);
    inspectDefinitions();
    showFirstOccurrence();
    publish(snapshot);
    const current = disclosures();
    checkViewport(
      !hd.activeElement.matches("aside > .proof summary") &&
        (current.length === 0 || !current[0].open),
      "Hosted refresh should discard stale definition disclosure and focus when it " + change,
    );
  }
  publish(definitionsSnapshot, false);
  inspectDefinitions();
  showFirstOccurrence();
  publish(definitionsSnapshot, false);
  inspectDefinitions();
  checkViewport(
    !disclosures()[0].open && disclosures()[1].open,
    "A fresh hosted load should use default definition disclosure",
  );
  const sectionSnapshot = {
    ...base,
    relationships: [
      ...base.relationships,
      { id: "local", source: "t", target: "c", kind: "reads", provenance: "parsed" },
    ],
    diagnostics: { warnings: ["First warning", "Second warning"], unresolved: [] },
  };
  for (const [tabNumber, owner, heading, changes] of /** @type {const} */ ([
    [5, "public.sum_orders", "Captured SQL", [
      { definitions: [{ ...base.definitions[0], sql: base.definitions[0].sql + ";" }, base.definitions[1]] },
      { objects: base.objects.map((o) => o.id === "f" ? { ...o, name: "replacement" } : o) },
    ]],
    [5, "public.orders", "Same-object details (1)", [
      { relationships: sectionSnapshot.relationships.map((r) =>
        r.id === "local" ? { ...r, provenance: "catalog" } : r) },
      { columns: base.columns.map((c) => c.id === "c" ? { ...c, name: "replacement" } : c) },
    ]],
    [0, "", "Analysis diagnostics", [
      { diagnostics: { warnings: ["First warning"], unresolved: [] } },
      { objects: base.objects.map((o) => ({ ...o, schema: "replacement" })) },
    ]],
  ])) {
    const sectionSummary = () => [...hd.querySelectorAll("aside summary")]
      .find((summary) => summary.textContent === heading);
    const selectSection = () => {
      hd.querySelectorAll("nav button")[tabNumber].click();
      if (owner) catalogButtons().find((b) => b.textContent === owner).click();
    };
    const openSection = () => {
      const summary = sectionSummary();
      assert(summary && !summary.parentElement.open, heading + " should start closed");
      summary.click();
      summary.focus({ preventScroll: true });
      assert(hd.activeElement === summary && summary.parentElement.open, heading + " should open and hold focus");
    };
    publish(sectionSnapshot, false);
    selectSection();
    openSection();
    publish(sectionSnapshot);
    checkViewport(
      sectionSummary().parentElement.open && hd.activeElement === sectionSummary(),
      "Identical refresh should preserve " + heading + " and its summary focus",
    );
    for (const change of changes) {
      publish(sectionSnapshot, false);
      selectSection();
      openSection();
      publish({ ...sectionSnapshot, ...change });
      checkViewport(
        !sectionSummary()?.parentElement.open && !hd.activeElement.matches("aside summary"),
        "Changed owner or content should drop " + heading + " disclosure and focus",
      );
    }
    publish(sectionSnapshot, false);
    selectSection();
    openSection();
    publish(sectionSnapshot, false);
    selectSection();
    checkViewport(
      !sectionSummary()?.parentElement.open && hd.activeElement !== sectionSummary(),
      "Fresh hosted load should use default disclosure for " + heading,
    );
  }
  const distantObjects = Array.from({ length: 110 }, (_, i) => ({
    id: "orders-" + i,
    schema: "public",
    name: "orders_" + String(i).padStart(3, "0"),
    kind: "table",
  }));
  const distantSnapshot = {
    ...reciprocal,
    objects: distantObjects,
    columns: [
      ...Array.from({ length: 8 }, (_, i) => ({
        id: "earlier-" + i,
        objectId: "orders-0",
        name: "column_" + i,
        position: i + 1,
        type: "integer",
      })),
      { id: "distant-id", objectId: "orders-105", name: "id", position: 1, type: "integer" },
      { id: "last-id", objectId: "orders-109", name: "id", position: 1, type: "integer" },
    ],
    relationships: [
      { id: "distant-ref", source: "orders-0", target: "last-id", kind: "reads", provenance: "parsed" },
    ],
  };
  const distantIndexSnapshot = {
    ...distantSnapshot,
    relationships: [
      { id: "late-pair", source: "orders-98", target: "orders-99", kind: "reads", provenance: "parsed" },
    ],
  };
  for (const [mapTab, name, selector] of [
    [2, "Dependency matrix", "text"],
    [3, "Arc diagram", "circle"],
  ]) {
    publish(distantIndexSnapshot, false);
    hd.querySelectorAll("nav button")[mapTab].click();
    const mark = () => hd.querySelector('.pan [aria-label="public.orders_098"] ' + selector);
    const hitMark = () => {
      const { x, y, width, height } = mark().getBoundingClientRect();
      return hd.elementFromPoint(x + width / 2, y + height / 2);
    };
    mark().scrollIntoView({ block: "center", inline: "center" });
    const { scrollLeft: left, scrollTop: top } = matrixPanel();
    const target = hitMark();
    assert((left > 0 || top > 0) && target === mark(), name + " distant object should be under the pointer");
    target.dispatchEvent(new hw.MouseEvent("click", { bubbles: true, detail: 1 }));
    checkViewport(
      hostedHeading() === "public.orders_098" && matrixPanel().scrollLeft === left &&
        matrixPanel().scrollTop === top && hitMark() === mark(),
      name + " object selection should preserve the viewport",
    );
    matrixPanel().scrollTo(left, top);
    const control = () => mark().parentElement;
    control().focus({ preventScroll: true });
    control().dispatchEvent(new hw.KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    checkViewport(
      matrixPanel().scrollLeft === left && matrixPanel().scrollTop === top &&
        hd.activeElement === control(),
      name + " keyboard selection should preserve the viewport and mark focus",
    );
  }
  for (const [mapTab, name] of [[1, "Orbital map"], [3, "Arc diagram"]]) {
    publish(distantIndexSnapshot, false);
    hd.querySelectorAll("nav button")[mapTab].click();
    if (mapTab === 1) zoomButton("Zoom in").click();
    scrollMatrixToEnd();
    const { scrollLeft: left, scrollTop: top } = matrixPanel();
    assert(left > 0 || top > 0, name + " should scroll in the fixture");
    publish(distantIndexSnapshot);
    checkViewport(
      matrixPanel().scrollLeft === left && matrixPanel().scrollTop === top,
      name + " refresh should preserve the viewport",
    );
  }
  publish(distantIndexSnapshot, false);
  hd.querySelectorAll("nav button")[4].click();
  const indexPanel = () => hd.querySelector(".pan");
  const distantLink = () =>
    [...indexPanel().querySelectorAll(".board button")].find((b) => b.textContent === "→ public.orders_099");
  distantLink().scrollIntoView({ block: "center" });
  const indexTop = indexPanel().scrollTop;
  const indexLeft = indexPanel().scrollLeft;
  const indexY = distantLink().getBoundingClientRect().top;
  const indexLinkVisible = () => {
    const { x, y, width, height } = distantLink().getBoundingClientRect();
    return hd.elementFromPoint(x + width / 2, y + height / 2) === distantLink();
  };
  assert(indexTop > 0, "Large Reference index should scroll to the distant dependency");
  assert(indexLinkVisible(), "Scrolled Reference index dependency should be visible");
  distantLink().dispatchEvent(new hw.MouseEvent("click", { bubbles: true, detail: 1 }));
  checkViewport(
    hostedHeading() === "public.orders_098 → public.orders_099" &&
      indexPanel().scrollTop === indexTop && indexPanel().scrollLeft === indexLeft &&
      distantLink().getBoundingClientRect().top === indexY && indexLinkVisible(),
    "Reference index pointer activation should keep the selected dependency in view",
  );
  indexPanel().scrollTo(indexLeft, indexTop);
  distantLink().focus({ preventScroll: true });
  distantLink().click();
  checkViewport(
    hd.activeElement === distantLink() && indexPanel().scrollTop === indexTop &&
      indexPanel().scrollLeft === indexLeft,
    "Reference index keyboard activation should preserve scroll and focus",
  );
  indexPanel().scrollTo(indexLeft, indexTop);
  distantLink().focus({ preventScroll: true });
  publish(distantIndexSnapshot);
  checkViewport(
    hd.activeElement === distantLink() && indexPanel().scrollTop === indexTop &&
      indexPanel().scrollLeft === indexLeft && hostedHeading() === "public.orders_098 → public.orders_099",
    "Hosted refresh should preserve Reference index scroll, dependency selection and focus",
  );
  publish(distantSnapshot, false);
  host.height = "650";
  hd.querySelectorAll("nav button")[5].click();
  const catalog = () => hd.querySelector(".catalog");
  const distantEntry = (name) => catalogButtons().find((b) => b.firstChild.textContent === name);
  const catalogColumn = (name) => distantEntry(name).parentElement.querySelector(".catalog-column");
  const hitCatalogEntry = (entry) => {
    const { x, y, width, height } = entry.getBoundingClientRect();
    return hd.elementFromPoint(x + width / 2, y + height / 2) === entry;
  };
  const clickCatalogEntry = (entry) => {
    assert(hitCatalogEntry(entry), "Explorer result should be visible under the pointer: " + entry.firstChild.textContent);
    entry.dispatchEvent(new hw.MouseEvent("click", { bubbles: true, detail: 1 }));
  };
  const distantName = "public.orders_105";
  assert(catalogColumn("public.orders_000"), "An earlier Explorer object should start expanded");
  const entry = distantEntry(distantName);
  const catalogTop = catalog().getBoundingClientRect().top;
  catalog().scrollTop = entry.getBoundingClientRect().top - catalogTop - catalog().clientHeight / 2;
  hw.scrollTo(0, hd.documentElement.scrollHeight);
  const entryTop = entry.getBoundingClientRect().top;
  const pageScroll = hw.scrollY;
  assert(pageScroll > 0, "Explorer fixture should have a scrolled page");
  clickCatalogEntry(entry);
  assert(
    hostedHeading() === distantName && !catalogColumn("public.orders_000") &&
      Math.abs(distantEntry(distantName).getBoundingClientRect().top - entryTop) < 1 &&
      hitCatalogEntry(catalogColumn(distantName)),
    "Explorer pointer selection should anchor the distant result when an earlier object collapses",
  );
  clickCatalogEntry(catalogColumn(distantName));
  assert(hostedHeading() === distantName + ".id", "Visible Explorer column should open its details");
  catalog().scrollTop = catalog().scrollHeight;
  const lastName = "public.orders_109";
  clickCatalogEntry(distantEntry(lastName));
  assert(
    hostedHeading() === lastName && hitCatalogEntry(distantEntry(lastName)) &&
      hitCatalogEntry(catalogColumn(lastName)) && hw.scrollY === pageScroll &&
      !hd.activeElement.closest(".catalog"),
    "Explorer pointer selection should reveal expanded columns at the viewport edge without moving page or focus",
  );
  clickCatalogEntry(catalogColumn(lastName));
  const catalogOffset = catalog().scrollTop;
  const referenceButton = () => hd.querySelector(".path button");
  referenceButton().focus({ preventScroll: true });
  referenceButton().click();
  checkViewport(
    catalogOffset > 0 && catalog().scrollTop === catalogOffset &&
      hd.activeElement === referenceButton() && hd.querySelector("aside > .proof"),
    "Inspecting Explorer evidence should preserve the catalog scroll and reference focus",
  );
  publish(distantSnapshot);
  checkViewport(
    catalog().scrollTop === catalogOffset && hd.activeElement === referenceButton() &&
      hd.querySelector("aside > .proof"),
    "Explorer refresh should preserve a surviving path, reference focus and catalog scroll",
  );
  referenceButton().focus({ preventScroll: true });
  publish({
    ...distantSnapshot,
    objects: distantSnapshot.objects.map((o) =>
      o.id === "orders-0" ? { ...o, name: "orders_changed" } : o),
  });
  checkViewport(
    referenceButton()?.textContent === "public.orders_changed" &&
      hd.activeElement !== referenceButton() && !hd.querySelector("aside > .proof"),
    "Explorer refresh should drop reference focus and evidence when a hop endpoint ID was reused",
  );
  publish(distantSnapshot);
  referenceButton().focus({ preventScroll: true });
  referenceButton().click();
  publish({ ...distantSnapshot, relationships: [] });
  checkViewport(
    catalog().scrollTop === catalogOffset && !referenceButton() &&
      !hd.activeElement.closest("#workspace") && !hd.querySelector("aside > .proof"),
    "Explorer refresh should clear a removed reference while preserving catalog scroll",
  );
  publish(distantSnapshot);
  catalog().scrollTop = catalogOffset;
  chooseFocusedOption("Direction", "outgoing");
  checkViewport(
    catalog().scrollTop === catalogOffset,
    "Changing Explorer direction should preserve catalog scroll",
  );
  catalog().scrollTop = catalogOffset;
  catalogColumn(lastName).focus({ preventScroll: true });
  publish(distantSnapshot);
  checkViewport(
    catalog().scrollTop === catalogOffset && hd.activeElement === catalogColumn(lastName),
    "Explorer refresh should preserve catalog scroll and surviving focused column",
  );
  publish({
    ...distantSnapshot,
    columns: distantSnapshot.columns.map((c) => c.id === "last-id" ? { ...c, name: "renamed" } : c),
  });
  checkViewport(
    hostedHeading() === lastName && hd.activeElement !== catalogColumn(lastName),
    "Explorer refresh should drop selection and focus on a reused column ID",
  );
  assert(!viewportFailures.length, viewportFailures.join("; "));
  host.height = "1200";
  publish(empty);
  assert(!hd.body.textContent.includes("orders"), "Host retained old object");
  await pick({
    ...base,
    objects: [
      base.objects[0],
      { id: "inner", schema: "public", name: "inner_report", kind: "view" },
      { id: "outer", schema: "public", name: "outer_report", kind: "matview" },
      { id: "sibling-report", schema: "public", name: "sibling_report", kind: "view" },
    ],
    columns: [
      ...base.columns.slice(0, 2),
      { id: "gross", objectId: "inner", name: "gross", position: 1, type: "integer" },
      { id: "joined", objectId: "inner", name: "sibling", position: 2, type: "date" },
      { id: "net", objectId: "outer", name: "net", position: 1, type: "integer" },
      { id: "other-date", objectId: "sibling-report", name: "date", position: 1, type: "date" },
    ],
    relationships: [
      { id: "gross-total", source: "gross", target: "c", kind: "selects", provenance: "parsed" },
      { id: "sibling-created", source: "joined", target: "sibling", kind: "selects", provenance: "parsed" },
      { id: "net-gross", source: "net", target: "gross", kind: "selects", provenance: "parsed" },
      { id: "date-created", source: "other-date", target: "joined", kind: "selects", provenance: "parsed" },
    ],
    definitions: [
      { ownerId: "inner", sql: "SELECT total AS gross, created AS sibling FROM orders" },
      { ownerId: "outer", sql: "SELECT gross AS net FROM inner_report" },
    ],
    evidence: [],
  });
  nav(5);
  clickText(".catalog button", "public.orders");
  clickText(".catalog button", "total");
  select(0, "incoming");
  select(1, "2");
  const columnPath = [...doc.querySelectorAll("aside .path")].find(
    (row) => row.textContent.includes("public.outer_report.net"),
  );
  assert(columnPath?.textContent.includes("public.inner_report.gross"),
    "Explorer should follow both column-level view hops");
  assert(![...doc.querySelectorAll("aside .path")].some((row) => row.textContent.includes("sibling")),
    "Explorer should exclude an unrelated sibling from the path");
  columnPath.querySelector("button:last-child").click();
  const workspace = doc.querySelector("#workspace");
  const catalogPane = workspace.querySelector(".explorer > section");
  const detailPane = workspace.querySelector(".explorer > aside");
  const hop = detailPane.querySelector(".explore-hop");
  frame.width = "1100";
  assert(detailPane.offsetTop === catalogPane.offsetTop, "Wide Explorer should show both panes side by side");
  workspace.dir = "rtl";
  const paneStyle = doc.defaultView.getComputedStyle(detailPane);
  assert(paneStyle.borderInlineStartWidth === "1px" && paneStyle.borderInlineEndWidth === "0px",
    "Explorer divider should follow the reading direction");
  workspace.removeAttribute("dir");
  assert(hop.offsetWidth < hop.parentElement.clientWidth, "Wide hop actions should fit their content");
  workspace.style.width = "480px";
  assert(detailPane.offsetTop > catalogPane.offsetTop, "Narrow workspace should stack Explorer panes in a wide window");
  assert(hop.offsetWidth === hop.parentElement.clientWidth, "Narrow hop actions should fill the row");
  workspace.style.removeProperty("width");
  frame.removeAttribute("width");
  const viewDefinitions = [...doc.querySelectorAll("aside .proof details pre")].map((node) => node.textContent);
  assert(viewDefinitions.length === 2 && viewDefinitions[0].includes("SELECT total AS gross") &&
    viewDefinitions[1].includes("SELECT gross AS net"),
    "Selected column-level hops should show both captured view definitions");
  const explore = (destination, tab, detail) => {
    const action = [...doc.querySelectorAll("aside .explore-hop")].find(
      (b) => b.textContent === "Explore " + destination,
    );
    if (!action) {
      flowFailures.push("Missing " + tab + " action to explore " + destination);
      return false;
    }
    action.focus();
    action.dispatchEvent(new doc.defaultView.MouseEvent("click", { bubbles: true, detail }));
    const heading = doc.querySelector("aside h2");
    const selection = doc.querySelector('.catalog [aria-pressed="true"]');
    assert(
      heading.textContent === destination && doc.activeElement === heading &&
        selection?.classList.contains("catalog-column") &&
        selection.firstChild.textContent === destination.split(".").at(-1) &&
        doc.querySelector("nav [aria-current=page]").textContent === tab &&
        !doc.querySelector("aside .explore-hop"),
      "Exploring " + destination + " should focus the destination, update its catalog selection and reset the path in " + tab,
    );
    return true;
  };
  const searchCatalog = (value) => {
    const search = doc.querySelector(".explorer input[type=search]");
    search.value = value;
    search.dispatchEvent(new Event("input"));
  };
  searchCatalog("orders");
  if (explore("public.inner_report.gross", "Object explorer", 0)) {
    assert(!doc.querySelector("input[type=search]").value, "A stale catalog search should clear for the destination");
    clickText(".catalog button", "public.orders");
    clickText(".catalog button", "total");
  }
  nav(6);
  select(0, "incoming");
  assert(doc.querySelector('svg [aria-label="public.inner_report.gross"]') &&
    doc.querySelector('svg [aria-label="public.outer_report.net"]') &&
    !doc.querySelector('svg [aria-label="public.sibling_report.date"]'),
    "Visual neighborhood should follow both column hops and omit the unrelated branch");
  select(0, "both");
  doc.querySelector('svg [aria-label="public.outer_report.net"]').dispatchEvent(new MouseEvent("click"));
  if (explore("public.outer_report.net", "Visual neighborhood", 1)) {
    doc.querySelector('svg [aria-label="public.orders.total"]').dispatchEvent(new MouseEvent("click"));
    searchCatalog("orders");
    if (explore("public.orders.total", "Visual neighborhood", 0))
      assert(doc.querySelector("input[type=search]").value === "orders", "A search matching the destination should survive");
  }
  assert(!flowFailures.length, flowFailures.join("; "));
}
