export default async function disclosures({ frame, doc, assert, pick }) {
  const sql = "SELECT * FROM orders";
  const snapshot = {
    format: "postgres-viz",
    version: 1,
    capturedAt: new Date().toISOString(),
    database: "disclosures",
    schemas: { include: null, exclude: [] },
    objects: [
      { id: "orders", schema: "public", name: "orders", kind: "table" },
      { id: "report", schema: "public", name: "report", kind: "view" },
    ],
    columns: [],
    relationships: [
      { id: "reads", source: "report", target: "orders", kind: "selects", provenance: "parsed" },
    ],
    definitions: [{ ownerId: "report", sql }],
    evidence: [
      { id: "occurrence", ownerId: "report", relationshipId: "reads", snippet: sql, provenance: "parsed" },
    ],
    diagnostics: { warnings: [], unresolved: [] },
  };
  await pick(snapshot);
  [...doc.querySelectorAll("nav button")].find((tab) => tab.textContent === "Reference index").click();
  doc.querySelector(".board .list button:nth-child(2)").click();
  const visibility = doc.querySelector("#visibility > summary");
  const definition = doc.querySelector("aside .proof details > summary");
  assert(visibility?.textContent === "Diagram visibility", "Missing Diagram visibility summary");
  assert(definition?.textContent === "Captured definition", "Missing Captured definition summary");

  function checkState(summary, open) {
    const style = frame.contentWindow.getComputedStyle(summary);
    assert(summary.parentElement.open === open, "Unexpected disclosure state for " + summary.textContent);
    assert(style.display === "list-item", "Missing native marker for " + summary.textContent);
    assert(
      style.textDecorationLine === (open ? "underline" : "none"),
      "Missing " + (open ? "open" : "closed") + " styling for " + summary.textContent,
    );
  }
  function dimensions(summary) {
    const range = doc.createRange();
    range.selectNodeContents(summary);
    const { width, height } = summary.getBoundingClientRect();
    const text = range.getBoundingClientRect();
    return [width, height, text.width, text.height].map((value) => value.toFixed(2)).join(", ");
  }

  const sizes = new Map(
    [visibility, definition].map((summary) => {
      checkState(summary, false);
      assert(summary.getBoundingClientRect().height > 0, "Hidden summary for " + summary.textContent);
      return [summary, dimensions(summary)];
    }),
  );
  for (const [summary, visibilityOpen, definitionOpen] of [
    [visibility, true, false],
    [definition, true, true],
    [visibility, false, true],
    [definition, false, false],
  ]) {
    summary.click();
    checkState(visibility, visibilityOpen);
    checkState(definition, definitionOpen);
    for (const [item, size] of sizes) {
      const actualSize = dimensions(item);
      assert(
        actualSize === size,
        "Summary dimensions changed for " + item.textContent + " from " + size + " to " + actualSize,
      );
    }
  }
}
