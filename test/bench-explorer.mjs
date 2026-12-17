// Build each checkout with mise exec -- node esbuild.mjs. Set CHROME_BIN as for test:ui.
// mise exec -- node test/bench-explorer.mjs ../baseline/dist/viewer dist/viewer 3600 7 > run.jsonl
// Each fresh browser measures synchronous events through layout in ms, excluding paint.
// Discard round zero and divide each baseline median by its candidate median.
// Append "navigate", "maps" or "evidence" for navigation, maps or captured SQL.
import { execFileSync } from "node:child_process";
import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import assert from "node:assert/strict";

function exercise(size, mode) {
  const one = (selector) => document.querySelector(selector);
  const proofs = mode === "evidence";
  const snapshot = {
    format: "postgres-viz",
    version: 1,
    database: "bench",
    capturedAt: "2026-01-01T00:00:00Z",
    schemas: { include: null, exclude: [] },
    objects: [],
    columns: [],
    relationships: [],
    definitions: [],
    evidence: [],
    diagnostics: { warnings: [], unresolved: [] },
  };
  for (let i = 0; i < size; i++) {
    const id = "r" + i;
    const view = i % 12 !== 0;
    snapshot.objects.push({
      id,
      schema: "sales",
      name: "ledger_" + i,
      kind: view ? "view" : "table",
    });
    const select = "SELECT * FROM sales.ledger_" + (i - 1);
    const sql = proofs ? select + " UNION ALL " + select : select;
    if (view) snapshot.definitions.push({ ownerId: id, sql });
    for (let j = 1; j <= 48; j++) {
      const name = i === 1 && j === 1 ? 'Straße "Net"' : "monthly_balance_" + j;
      snapshot.columns.push({ id: id + "_" + j, objectId: id, name, type: "numeric", position: j });
      if (view) {
        const edge = "e" + i + "_" + j;
        snapshot.relationships.push({
          id: edge,
          source: proofs ? id : id + "_" + j,
          target: "r" + (i - 1) + "_" + j,
          kind: proofs ? "reads" : "selects",
          provenance: "parsed",
        });
        if (proofs) {
          for (const start of [sql.indexOf("*"), sql.lastIndexOf("*")])
            snapshot.evidence.push({
              id: edge + "-" + start,
              relationshipId: edge,
              ownerId: id,
              snippet: select,
              provenance: "parsed",
              start,
              end: start + 1,
            });
        }
      }
    }
  }
  if (proofs) {
    snapshot.objects.push(
      { id: "audit", name: "audit", schema: "sales", kind: "table" },
      { id: "key", parentId: "audit", name: "audit_fk", schema: "sales", kind: "constraint" },
      { id: "idx", parentId: "audit", name: "audit_idx", schema: "sales", kind: "index" },
    );
    for (let j = 1; j <= 24; j++) {
      const id = "audit_" + j;
      snapshot.columns.push({
        id,
        name: "value_" + j,
        objectId: "audit",
        type: "numeric",
        position: j,
      });
      snapshot.relationships.push(
        { id: "index_" + j, source: "idx", target: id, kind: "indexes", provenance: "catalog" },
        {
          id: "fk_" + j,
          source: id,
          target: "r0_" + j,
          kind: "fk",
          constraintId: "key",
          position: j,
          provenance: "catalog",
        },
      );
    }
  }
  const times = {},
    results = {};
  function measure(name, action) {
    const start = performance.now();
    action();
    void document.body.offsetHeight;
    times[name] = performance.now() - start;
    const html = document.body.innerHTML;
    let hash = 0;
    for (let i = 0; i < html.length; i++) hash = (Math.imul(hash, 31) + html.charCodeAt(i)) | 0;
    results[name] = [
      hash,
      html.length,
      one(".explorer aside h2")?.textContent,
      ...Array.from(document.querySelectorAll(".explorer select"), (s) => s.value),
    ];
  }
  measure("load", () =>
    window.dispatchEvent(
      new MessageEvent("message", {
        data: { type: "snapshot", revision: 1, snapshot },
      }),
    ),
  );
  const tab = (n) => document.querySelectorAll("nav button")[n].click();
  if (mode === "maps" || proofs) {
    function verifyEvidence(owner) {
      const sql = snapshot.definitions.find((d) => d.ownerId === "r" + owner).sql;
      const ranges = [...CSS.highlights.get("pgviz-evidence")];
      if (
        ranges.length !== 96 ||
        ranges.some(
          (range, i) =>
            range.startContainer.data !== sql ||
            range.toString() !== "*" ||
            range.startOffset !== (i % 2 ? sql.lastIndexOf("*") : sql.indexOf("*")),
        )
      )
        throw Error("wrong SQL occurrence");
      one("aside .proof button").click();
      if (
        window.lastMessage.evidenceId !== "e" + owner + "_1-7" ||
        window.lastMessage.revision !== 1
      )
        throw Error("wrong editor target");
    }
    const zoom = (name, label) => {
      const control = [...document.querySelectorAll(".tools button")].find(
        (b) => b.textContent === label,
      );
      measure(name, () => control.click());
    };
    const activate = (name, label) => {
      const mark = one('.pan svg [aria-label="' + label + '"]');
      if (mark)
        measure(name, () =>
          mark.dispatchEvent(new MouseEvent("click", { bubbles: true, detail: 1 })),
        );
      else {
        const text = label.includes(" → ") ? "→ " + label.split(" → ")[1] : label.slice(6);
        const control = [...document.querySelectorAll(".board button")].find(
          (b) => b.textContent === text,
        );
        measure(name, () => control.click());
      }
      if (one("aside h2").textContent !== label) throw Error("wrong selection " + label);
    };
    for (const [i, name] of ["orbit", "matrix", "arc", "board"].entries()) {
      measure(name + "Open", () => tab(i + 1));
      if (i < 3) {
        zoom(name + "Fit", "Fit");
        const width = one(".pan svg").getBoundingClientRect().width;
        zoom(name + "Zoom", "Zoom in");
        if (one(".pan svg").getBoundingClientRect().width <= width) throw Error("zoom failed");
      }
      activate(name + "Object", "sales.ledger_2");
      activate(name + "Link", "sales.ledger_1 → sales.ledger_0");
      if (document.querySelectorAll("aside .proof").length !== 48) throw Error("missing evidence");
      if (proofs) verifyEvidence(1);
      const picker = one(".tools select");
      const last = Math.floor(size / 12) * 12 - 2;
      picker.value = "r" + last;
      measure(name + "Picker", () => picker.dispatchEvent(new Event("change")));
      const source = "sales.ledger_" + last;
      if (one("aside h2").textContent !== source) throw Error("wrong picker selection");
      const title = source + " → sales.ledger_" + (last - 1);
      const link = [...document.querySelectorAll("aside .list button")].find(
        (b) => b.textContent === title,
      );
      measure(name + "Sidebar", () => link.click());
      if (proofs) verifyEvidence(last);
      if (
        one("aside h2").textContent !== title ||
        one("aside .proof pre")?.textContent !== "SELECT * FROM sales.ledger_" + (last - 1)
      )
        throw Error("wrong sidebar evidence");
    }
    if (proofs) {
      tab(5);
      for (const [action, label, count] of [
        ["tableDetails", "sales.audit", 24],
        ["foreignKey", "sales.audit.audit_fk", 24],
        ["indexDetails", "sales.audit_idx", 0],
      ]) {
        const entry = [...document.querySelectorAll(".catalog button")].find(
          (b) => b.textContent === label,
        );
        measure(action, () => entry.click());
        if (
          one("aside h2").textContent !== label ||
          document.querySelectorAll("aside .proof").length !== count
        )
          throw Error("wrong details for " + label);
        if (action === "tableDetails") {
          const direction = one(".explorer aside select");
          direction.value = "outgoing";
          measure("tableDependencies", () => direction.dispatchEvent(new Event("change")));
          const fk = one(".path button");
          if (!fk.textContent.startsWith("sales.ledger_0.")) throw Error("missing foreign key");
          measure("foreignKeyPath", () => fk.click());
          if (document.querySelectorAll("aside .proof").length !== count + 1)
            throw Error("wrong path details");
        }
      }
    }
    return { times, results, browser: navigator.userAgent };
  }
  measure("open", () => tab(5));
  const change = (i, value) => {
    const select = document.querySelectorAll(".explorer aside select")[i];
    select.value = value;
    select.dispatchEvent(new Event("change"));
  };
  if (mode === "navigate") {
    const all = (selector) => document.querySelectorAll(selector);
    const expect = (condition, name) => {
      if (!condition) throw Error(name);
    };
    measure("select", () => all(".catalog-column")[2].click());
    expect(all(".path button").length === 3, "missing two-hop path");
    measure("twoHop", () => all(".path button")[2].click());
    expect(all(".proof pre").length === 2, "missing evidence");
    measure("follow", () => all(".explore-hop")[1].click());
    expect(one("aside h2").textContent === "sales.ledger_2.monthly_balance_3", "wrong destination");
    measure("direction", () => change(0, "outgoing"));
    expect(
      one(".path button").textContent === "sales.ledger_1.monthly_balance_3",
      "wrong direction",
    );
    measure("depth", () => change(1, "1"));
    expect(all(".path button").length === 1, "wrong depth");
    measure("sibling", () => all(".catalog-column")[3].click());
    expect(one("aside h2").textContent === "sales.ledger_2.monthly_balance_4", "wrong sibling");
    measure("visual", () => tab(6));
    expect(all("aside svg").length === 2, "missing diagrams");
    measure("graphDirection", () => change(0, "outgoing"));
    expect(all("aside svg").length === 1, "wrong diagram count");
    measure("graphEvidence", () =>
      one('svg [aria-label="sales.ledger_1.monthly_balance_4"]').dispatchEvent(
        new MouseEvent("click", { bubbles: true }),
      ),
    );
    expect(one(".proof pre")?.textContent === snapshot.definitions[1].sql, "wrong SQL");
    measure("back", () => tab(5));
    expect(!one(".proof") && all(".path button").length === 1, "stale diagram");
    return { times, results, browser: navigator.userAgent };
  }
  const input = one("input[type=search]");
  for (const [name, term, count] of [
    ["missing", "unknown_account", 0],
    ["qualified", "LEDGER_12.monthly_balance_45", 2],
    ["unicode", "STRASSE", 2],
    ["quoted", 'ße "Net"', 2],
    ["column", "ledger_1.monthly_balance_3", 12],
  ]) {
    input.value = term;
    measure(name, () => input.dispatchEvent(new Event("input")));
    if (document.querySelectorAll(".catalog button").length !== count) throw Error(name);
  }
  measure("select", () => one(".catalog-column").click());
  if (one(".explorer aside h2").textContent !== "sales.ledger_1.monthly_balance_3")
    throw Error("wrong selection");
  measure("depth", () => change(1, "1"));
  if (document.querySelectorAll(".path button").length !== 1) throw Error("wrong depth");
  measure("direction", () => change(0, "outgoing"));
  if (one(".path button").textContent !== "sales.ledger_0.monthly_balance_3")
    throw Error("wrong direction");
  measure("hop", () => one(".path button").click());
  if (one(".proof pre")?.textContent !== snapshot.definitions[0].sql) throw Error("wrong SQL");
  measure("visual", () => tab(6));
  if (!one(".explorer svg")) throw Error("missing diagram");
  return { times, results, browser: navigator.userAgent };
}

const [before, after, size = "1200", rounds = "7", mode = "search"] = process.argv.slice(2);
assert.ok(["search", "navigate", "maps", "evidence"].includes(mode));
const work = mkdtempSync(join(tmpdir(), "explorer-"));
try {
  const html = join(work, "index.html");
  for (let round = 0; round <= Number(rounds); round++) {
    const pair = {};
    for (const variant of round % 2 ? ["after", "before"] : ["before", "after"]) {
      const dir = variant === "before" ? before : after;
      for (const file of ["main.js", "style.css"]) cpSync(join(dir, file), join(work, file));
      writeFileSync(
        html,
        readFileSync(join(dir, "index.html"), "utf8").replace(
          "</head>",
          () =>
            `<script>
        window.acquireVsCodeApi = () => ({postMessage(message) { window.lastMessage = message; }});
        window.onload = () => {
          try { document.body.textContent = JSON.stringify((${exercise})(${Number(size)}, ${JSON.stringify(mode)})); }
          catch (e) { document.body.textContent = e.stack + document.querySelector("#error")?.textContent; }
        };
        </script></head>`,
        ),
      );
      const dom = execFileSync(
        process.env.CHROME_BIN || "chromium",
        [
          "--headless",
          "--disable-gpu",
          "--dump-dom",
          "--user-data-dir=" + join(work, "profile"),
          pathToFileURL(html).href,
        ],
        { encoding: "utf8", timeout: 60000, stdio: ["ignore", "pipe", "pipe"] },
      );
      pair[variant] = JSON.parse(dom.match(/<body[^>]*>([\s\S]*)<\/body>/)[1]);
    }
    assert.deepEqual(pair.after.results, pair.before.results);
    console.log(JSON.stringify({ round, size: Number(size), mode, ...pair }));
  }
} finally {
  rmSync(work, { recursive: true, force: true });
}
