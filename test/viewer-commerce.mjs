export default async function commerce({ frame, doc, assert, pick }) {
  for (let i = 0; i < 150 && !frame.contentDocument.querySelector("nav button"); i++)
    await new Promise((resolve) => setTimeout(resolve, 10));
  const one = (selector) => doc.querySelector(selector);
  const find = (selector, text) =>
    [...doc.querySelectorAll(selector)].find((node) => node.textContent === text);
  const heading = () => one(".explorer aside h2");
  const fits = (node) => node.scrollWidth <= node.clientWidth + 1;
  const choose = (value) => {
    const direction = one(".explorer aside select");
    direction.value = value;
    direction.dispatchEvent(new Event("change"));
  };
  const findObject = find("header button", "Find object or column");
  assert(findObject, "Missing global search");
  findObject.click();
  const search = one('.explorer input[type="search"]');
  assert(search && doc.activeElement === search, "Search did not focus the catalog");
  search.value = "outstanding";
  search.dispatchEvent(new Event("input"));
  one(".catalog-column").click();
  assert(heading().textContent === "reporting.receivables.outstanding", "Wrong column selected");
  assert(fits(heading()), "Qualified name clipped at 320px");
  assert(fits(one(".catalog")), "Indented catalog column overflows");
  assert(one(".catalog-column").clientHeight >= 42, "Small touch target in column results");
  const reverse = find("aside button", "View 3 outgoing paths");
  assert(reverse, "Missing outgoing paths shortcut");
  reverse.click();
  const id = "billing.invoices.id";
  const hop = find(".path button", id);
  assert(hop && fits(hop), "Two-hop path unreadable");
  hop.click();
  assert(doc.querySelectorAll(".path.selected button").length === 2, "Incomplete path highlight");
  const jump = find(".trail button", "Hop 2: " + id);
  assert(jump && fits(jump), "Missing or clipped hop shortcut");
  jump.click();
  assert(doc.activeElement === doc.querySelectorAll(".hop-actions")[1], "Wrong hop focused");
  const open = find(".explore-hop", "Explore " + id);
  assert(open && fits(open) && open.clientHeight >= 42, "Explore action clipped or too small");
  assert([...doc.querySelectorAll(".proof h3")].every(fits), "Evidence heading clipped");
  assert(fits(doc.documentElement), "Page overflows on mobile");
  open.focus();
  open.click();
  assert(heading().textContent === id && !one(".hop-actions"), "Stale hop after navigating");
  assert(!one('.explorer input[type="search"]').value, "Stale search hides new column");
  const active = one('.catalog-column[aria-pressed="true"]').getBoundingClientRect();
  const pane = one(".catalog").getBoundingClientRect();
  assert(active.top >= pane.top - 1 && active.bottom <= pane.bottom + 1,
    "New selection outside the visible catalog");
  find("nav button", "Visual neighborhood").click();
  choose("both");
  const target = "reporting.open_invoices.amount";
  const node = one('svg [aria-label="' + target + '"]');
  assert(node, "Incoming node missing in both directions");
  node.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  find(".explore-hop", "Explore " + target).click();
  assert(heading().textContent === target, "Wrong endpoint in both directions");
  assert(fits(doc.documentElement), "Neighborhood overflows on mobile");
  find("nav button", "Object explorer").click();
  choose("incoming");
  find(".path button", "reporting.receivables").click();
  find(".explore-hop", "Explore reporting.receivables").click();
  assert(heading().textContent === "reporting.receivables" &&
    one('.catalog [aria-pressed="true"]').textContent === "reporting.receivables",
    "Exploring an object should select its catalog entry");
  find("nav button", "Orbital map").click();
  const map = one(".pan svg");
  const mark = (name) => map.querySelector('[aria-label="' + name + '"]');
  const labeled = (name) => mark(name).querySelector("text");
  assert(map.querySelectorAll("circle").length === 161, "Lost orbital objects");
  assert(find(".pan svg text", "billing"), "Missing schema label");
  assert(labeled("reporting.receivables") && labeled("reporting.open_invoices"),
    "Missing selected object or adjacent object");
  const other = "billing.net(numeric)";
  assert(!labeled(other), "Unrelated label visible");
  mark(other).focus();
  assert(labeled(other), "Focused object has no label");
  mark(other).dispatchEvent(new MouseEvent("click", { bubbles: true }));
  mark(other).blur();
  assert(labeled(other) && !labeled("reporting.receivables"), "Stale orbital selection");
  const count = () => map.querySelectorAll("text").length;
  const initial = count();
  find(".tools button", "Zoom in").click();
  assert(count() > initial, "Zoom should reveal more labels");
  find(".tools button", "Fit").click();
  assert(count() === initial, "Fit should restore focused labels");
  doc.dispatchEvent(new frame.contentWindow.KeyboardEvent("keydown",{key:"k",metaKey:true}));
  const palette = one("dialog[open] input");
  assert(palette,"Missing command palette");
  palette.value = "a";
  palette.dispatchEvent(new Event("input"));
  assert(doc.querySelectorAll("dialog button").length === 80,"Palette limit includes commands");
  palette.value = "billing.net(numeric)";
  palette.dispatchEvent(new Event("input"));
  find("dialog button","billing.net(numeric)").click();
  assert(one(".trace-map")?.textContent.includes("receivables"),"Missing third hop");
  const nav = title => find("nav button", title).click();
  const traceNode = name => find(".trace-node strong", name).parentElement;
  traceNode("receivables").click();
  const hops = () => doc.querySelectorAll(".route-steps button");
  assert(hops().length === 3, "Expected three pinned hops");
  hops()[0].click();
  assert(one(".trace-detail .proof")?.textContent.includes("billing.net(numeric)"), "Missing first hop proof");
  assert(one('.trace-detail [aria-label="Highlighted SQL: billing.net"], .trace-detail mark'), "Missing SQL highlight");
  assert(traceNode("receivables").ariaPressed === "true" && traceNode("invoice_open_amount").ariaPressed === "false", "Lost the selected route");
  find("nav button","Routes").click();
  assert(one(".routes")?.textContent.includes("open_invoices"),"Missing intermediate route");
  assert(hops()[0].ariaPressed === "true", "Lost inspected hop on switching to Routes");
  const trace = () => {
    find("#workspace button", "View trace JSON").click();
    const json = JSON.parse(one(".trace-json textarea").value);
    find(".trace-json button", "Close").click();
    return json;
  };
  const pinned = trace();
  const changeTrace = (name, value) => {
    const select = one(`.trace-panel select[aria-label="${name}"]`);
    select.value = value;
    select.dispatchEvent(new Event("change"));
  };
  find(".trace-panel button", "Who uses this?").click();
  assert(hops()[0].ariaPressed === "true", "The active direction reset the inspected hop");
  changeTrace("Hop depth", "4");
  assert(hops()[0].ariaPressed === "true" && trace().route.at(-1).name === "reporting.receivables",
    "Increasing depth should preserve the pinned destination and inspected hop");
  const call = pinned.hops[0].relationships[0];
  assert(pinned.hops.length === 3 && pinned.direction === "incoming" &&
    call.sourceName === "billing.invoice_total(bigint, bigint)" && call.targetName === other &&
    call.provenance === "catalog" && call.evidence[0].provenance === "parsed", "Wrong trace direction or evidence");
  nav("Schema overview");
  assert(one(".pan table"), "Schema dependencies must remain available outside focus");
  nav("Schema focus");
  assert(!one(".pan table") && fits(doc.documentElement), "Schema focus should have its own responsive tab");
  const focus = one(".schema-focus select");
  focus.value = "billing";
  focus.dispatchEvent(new Event("change"));
  const neighbor = name => find(".schema-in strong", name).parentElement;
  assert(neighbor("reporting").textContent.includes("4 object pairs") &&
    neighbor("reporting").textContent.includes("10 relationships"), "Incorrect schema pair counts");
  neighbor("reporting").click();
  find(".schema-focus button", "Show reverse").click();
  assert(one(".schema-focus .proof").textContent.includes("reporting.record_credit()"), "Missing reverse trigger");
  neighbor("payments").click();
  assert(one(".schema-focus .proof").textContent.includes("invoice_id") &&
    one(".schema-focus .proof").textContent.includes("tenant_id"), "Composite key split across proofs");
  find(".schema-focus button", "Inspect in Map").click();
  const fk = trace();
  assert(fk.direction === "outgoing" && fk.hops.length === 1 &&
    fk.hops[0].relationships.length === 2, "Wrong direct pair handoff");
  assert(fits(doc.documentElement), "Pinned trace overflows on mobile");
  doc.dispatchEvent(new frame.contentWindow.KeyboardEvent("keydown",{key:"k",metaKey:true}));
  palette.value = "reporting.receivables.outstanding";
  palette.dispatchEvent(new Event("input"));
  find("dialog button", palette.value).click();
  assert(trace().grouping === "column-first", "Column start grouped with unrelated columns");
  const scope = one('select[aria-label="Endpoint grouping"]');
  scope.value = "exact";
  scope.dispatchEvent(new Event("change"));
  hops()[0].click();
  assert(one(".trace-detail .proof").textContent.includes("no SQL span recorded") &&
    !one('.trace-detail [aria-label^="Highlighted SQL:"], .trace-detail mark') &&
    trace().hops[0].relationships[0].evidence.length === 0, "Inferred column link must only show context");
  find("nav button","Migration review").click();
  assert(one("textarea"),"No migration input for CLI snapshot");
  const sql = one("textarea");
  find("#workspace button","Try Commerce example").click();
  assert(sql.value.includes("ALTER TABLE billing.invoices"),"Missing migration example");
  sql.value = "ALTER TABLE billing.invoices DROP COLUMN missing, ALTER COLUMN total TYPE integer; SELECT 1;";
  sql.dispatchEvent(new Event("input"));
  find("#workspace button","Review migration").click();
  for(let i=0;i<200 && !one(".review-list");i++)await new Promise(r=>setTimeout(r,10));
  assert(one(".review-list"),"Migration report missing");
  assert(one("#workspace").textContent.includes("Partial review"),"Missing partial review warning");
  assert(one("#workspace").textContent.includes("Statement 1, action 1") &&
    one(".change small").textContent.includes("Statement 1, action 2"),
    "A partial ALTER TABLE should identify both the skipped and reviewed actions");
  const affected=find(".review-list strong","reporting.receivables");
  assert(affected,"Missing downstream materialized view");
  affected.parentElement.click();
  await new Promise(r=>setTimeout(r,10));
  const intermediate=find(".review-list button","reporting.open_invoices");
  assert(intermediate,"Missing affected path");
  intermediate.click();
  assert(one(".trace-map")?.textContent.includes("receivables"),"Cannot trace affected object");
  find("nav button","Migration review").click();
  assert(one("textarea").value===sql.value && one(".review-list"),"Lost review on return");
  const loadSql = (contents) => {
    const file = one('.trace-panel input[type="file"]');
    const transfer = new DataTransfer();
    transfer.items.add(new File([contents], "change.sql"));
    file.files = transfer.files;
    return file.onchange();
  };
  const pending = loadSql("DROP TABLE billing.invoices;");
  await loadSql(new Uint8Array(1048577));
  await pending;
  assert(one("textarea").value === sql.value && one("#workspace").textContent.includes("1 MiB") &&
    !find("#workspace button", "Review migration").disabled,
    "An earlier read must not replace the SQL or hide a later file error");
  nav("Object explorer");
  nav("Migration review");
  assert(!one(".review-list"), "A failed file selection should not restore the old report");
  await loadSql("DROP VIEW reporting.open_invoices;\r\n");
  assert(!one(".review-list") && one("textarea").value==="DROP VIEW reporting.open_invoices;\n",
    "File selection should replace SQL and clear the previous review");

  await loadSql(new Uint8Array([0xff]));
  assert(one("#workspace").textContent.includes("UTF-8") && one("textarea").value.startsWith("DROP VIEW"),
    "Invalid UTF-8 must not silently replace SQL in the editor");

  const local = await (await fetch("/examples/commerce/commerce.pgviz.json")).json();
  await pick({ ...local, database: "local copy" });
  find("nav button", "Migration review").click();
  assert(!one("textarea") && one("#workspace").textContent.includes("postgres-viz open"),
    "A local file must not send SQL to the previous snapshot's reviewer");

  // Both branches reach f. Changing d to e can keep b by going through y.
  await pick({
    ...local, columns: [], definitions: [], evidence: [], diagnostics: { warnings: [], unresolved: [] },
    objects: Array.from("rabcdefgxy", id => ({ id, name: id, schema: "s", kind: "view" })),
    relationships: ["ra","rb","ac","bc","ax","by","cd","xe","ye","df","ef","fg"].map(id => ({
      id, source: id[1], target: id[0], kind: "reads", provenance: "catalog",
    })),
  });
  nav("Map");
  changeTrace("Hop depth", "5");
  assert(hops().length === 5, "An automatic route should follow the new hop depth");
  hops()[1].click();
  changeTrace("Route via", "b");
  hops()[3].click();
  changeTrace("Route via", "e");
  nav("Routes");
  assert(trace().route.map(node => node.id).join("") === "rbyefg",
    "A later branch choice changed the earlier branch in the exported route");
  assert(hops()[3].ariaPressed === "true", "Changing Route via should keep the same hop open");
}
