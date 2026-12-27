export default async function highlights({ frame, doc, assert, pick, hostedViewer }) {
  const win = frame.contentWindow;
  const name = "pgviz-evidence";
  const registry = win.CSS.highlights;
  const native =
    registry &&
    typeof win.Highlight === "function" &&
    win.CSS.supports("selector(::highlight(" + name + "))");
  const sql = "SELECT '😀', total FROM orders";
  const match = "total";
  const start = sql.indexOf(match);
  const end = start + match.length;
  const snapshot = {
    format: "postgres-viz",
    version: 1,
    database: "highlight",
    capturedAt: new Date().toISOString(),
    schemas: { include: null, exclude: [] },
    objects: [
      { id: "orders", schema: "public", name: "orders", kind: "table" },
      { id: "report", schema: "public", name: "report", kind: "view" },
    ],
    columns: [{ id: "total", objectId: "orders", name: "total", position: 1, type: "integer" }],
    relationships: [
      { id: "reads", source: "report", target: "total", kind: "selects", provenance: "catalog" },
    ],
    definitions: [{ ownerId: "report", sql }],
    evidence: [
      {
        id: "occurrence",
        ownerId: "report",
        relationshipId: "reads",
        snippet: match,
        start,
        end,
        provenance: "parsed",
      },
    ],
    diagnostics: { warnings: [], unresolved: [] },
  };
  const unrelated = native && new win.Highlight();
  if (unrelated) registry.set("unrelated", unrelated);
  await pick(snapshot);
  assert(doc.querySelector("h1").textContent === snapshot.database, "Snapshot did not load");
  function tab(title, root = doc) {
    [...root.querySelectorAll("nav button")]
      .find((button) => button.textContent === title)
      .click();
  }
  function choosePath() {
    const path = doc.querySelector("aside .path button");
    path.focus();
    path.click();
    assert(
      doc.activeElement === doc.querySelector("aside .path button"),
      "Reference lost focus on redraw",
    );
  }
  function chooseColumn() {
    tab("Object explorer");
    [...doc.querySelectorAll(".catalog button")]
      .find((button) => button.textContent.startsWith(match))
      .click();
    choosePath();
  }
  function checkDefinition() {
    const definition = doc.querySelector("aside .proof details");
    const summary = definition.querySelector("summary");
    const pre = definition.querySelector("pre");
    assert(
      summary.textContent === "Captured definition" && !definition.open,
      "Unexpected disclosure state",
    );
    summary.focus();
    summary.click();
    assert(
      definition.open && doc.activeElement === summary,
      "Disclosure did not open with focus preserved",
    );
    assert(pre.textContent === sql, "Captured SQL changed");
    if (native) {
      const node = pre.firstChild;
      assert(
        pre.childNodes.length === 1 && node.nodeType === Node.TEXT_NODE,
        "Expected SQL in one text node",
      );
      assert(
        pre.getAttribute("role") === "group" &&
          pre.getAttribute("aria-label") === "Highlighted SQL: " + match,
        "Native highlight lacks an accessible label for the highlighted SQL",
      );
      const highlight = registry.get(name);
      assert(
        highlight?.size === 1 && registry.size === 2,
        "Expected one viewer highlight with one range",
      );
      const [range] = highlight;
      assert(
        range.startContainer === node &&
          range.endContainer === node &&
          node.isConnected &&
          range.startOffset === start &&
          range.endOffset === end,
        "Highlight range did not match the mounted SQL's UTF-16 offsets",
      );
      const span = doc.createRange();
      span.setStart(range.startContainer, range.startOffset);
      span.setEnd(range.endContainer, range.endOffset);
      assert(span.toString() === match, "Highlight selected the wrong SQL");
    } else {
      const marks = pre.querySelectorAll("mark");
      assert(marks.length === 1 && marks[0].textContent === match, "Missing fallback marking");
      assert(!pre.hasAttribute("aria-label"), "Fallback marking has a redundant highlight label");
      assert(!registry?.has(name), "Fallback registered a custom highlight");
    }
    const selection = win.getSelection();
    const all = doc.createRange();
    all.selectNodeContents(pre);
    selection.removeAllRanges();
    selection.addRange(all);
    assert(selection.toString() === sql, "Captured SQL cannot be selected as one string");
    selection.removeAllRanges();
    return pre;
  }
  tab("Map");
  assert(!native || registry.has(name), "Missing initial trace highlight");
  [...doc.querySelectorAll(".trace-detail button")].find(b => b.textContent === "Clear route").click();
  assert(!registry?.has(name) && !doc.querySelector(".trace-detail mark"),
    "Clearing a route should release the inspected hop's SQL highlight");
  chooseColumn();
  const first = checkDefinition();
  choosePath();
  const second = checkDefinition();
  assert(
    !first.isConnected && first !== second,
    "Path redraw did not replace the first definition",
  );
  tab("Schema overview");
  assert(!second.isConnected && !registry?.has(name), "Navigation left a stale highlight");
  assert(
    !unrelated || registry.get("unrelated") === unrelated,
    "Navigation deleted an unrelated highlight",
  );
  chooseColumn();
  checkDefinition();

  const { host, hd: hosted, publish } = await hostedViewer(1000, 700);
  const localSql = sql + " WHERE total > 0";
  const localEvidence = { ...snapshot.evidence[0], ownerId: "orders" };
  const localSnapshot = {
    ...snapshot,
    relationships: [{ ...snapshot.relationships[0], source: "orders", kind: "reads" }],
    definitions: [{ ownerId: "orders", sql: localSql }],
    evidence: [localEvidence],
  };
  publish(localSnapshot);
  tab("Object explorer", hosted);
  [...hosted.querySelectorAll(".catalog button")]
    .find((button) => button.textContent === "public.orders")
    .click();
  const localSummary = () =>
    [...hosted.querySelectorAll("aside > details > summary")].find(
      (summary) => summary.textContent === "Same-object details (1)",
    );
  host.focus();
  localSummary().click();
  localSummary().focus();
  assert(
    localSummary().parentElement.open && hosted.activeElement === localSummary(),
    "Same-object details did not open with focus",
  );
  publish(localSnapshot);
  assert(
    localSummary().parentElement.open && hosted.activeElement === localSummary(),
    "Unchanged range lost the Same-object details open state or focus",
  );
  const moved = localSql.lastIndexOf(match);
  publish({
    ...localSnapshot,
    evidence: [{ ...localEvidence, start: moved, end: moved + match.length }],
  });
  assert(
    !localSummary().parentElement.open && hosted.activeElement !== localSummary(),
    "Moved range preserved the Same-object details open state or focus",
  );
  const ranged = { ...localEvidence, end: start };
  const unspanned = {
    ...localEvidence,
    id: "second-occurrence",
    start: undefined,
    end: undefined,
  };
  publish({ ...localSnapshot, evidence: [ranged, unspanned] });
  localSummary().click();
  localSummary().focus();
  assert(
    localSummary().parentElement.open && hosted.activeElement === localSummary(),
    "Same-object details did not reopen with focus",
  );
  publish({
    ...localSnapshot,
    evidence: [
      { ...ranged, start: undefined, end: undefined },
      { ...unspanned, start, end: start },
    ],
  });
  assert(
    !localSummary().parentElement.open && hosted.activeElement !== localSummary(),
    "Range moved between identical occurrences preserved the open state or focus",
  );
  host.remove();
}
