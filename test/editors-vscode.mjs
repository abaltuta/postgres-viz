import assert from "node:assert/strict";
import test from "node:test";
import { EventEmitter } from "node:events";
import { readFile, stat, writeFile } from "node:fs/promises";
import * as disk from "node:fs/promises";
import { rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { createRequire } from "node:module";
import { dirname, posix } from "node:path";
import { setTimeout } from "node:timers/promises";
import { compileFunction } from "node:vm";
import { build } from "esbuild";

const uri = (path) => ({ path, fsPath: path, scheme: "file", toString: () => `file://${path}` });
const assets = uri("/extension/dist/viewer");
const file = uri("/space folder/database.pgviz.json");
const workspaceSource = uri("/space folder/migrations/001/up.sql");
const sql = "CREATE VIEW inventory AS SELECT id FROM item;";
const evidence = {
  id: "proof",
  relationshipId: "read",
  ownerId: "inventory",
  provenance: "parsed",
  snippet: "id",
  start: sql.indexOf("id"),
  end: sql.indexOf("id") + 2,
};
const definitionEvidence = {
  id: "definition-proof",
  relationshipId: "read",
  ownerId: "inventory",
  provenance: "catalog",
  snippet: "",
};
const snapshot = {
  format: "postgres-viz",
  version: 1,
  capturedAt: "2026-01-01T00:00:00Z",
  database: "old",
  schemas: { include: null, exclude: [] },
  objects: [
    { id: "inventory", schema: "public", name: "inventory", kind: "view" },
    { id: "item", schema: "public", name: "item", kind: "table" },
  ],
  columns: [{ id: "item-id", objectId: "item", name: "id", type: "int", position: 1 }],
  relationships: [
    { id: "read", source: "inventory", target: "item-id", kind: "reads", provenance: "parsed" },
  ],
  definitions: [{ ownerId: "inventory", sql }],
  evidence: [evidence, definitionEvidence],
  diagnostics: { warnings: [], unresolved: [] },
};
const files = new Map([
  [file.path, JSON.stringify({ ...snapshot, database: "before ready" })],
  [workspaceSource.path, `-- migration\n${sql}`],
  [
    `${assets.path}/index.html`,
    await readFile(new URL("../viewer/index.html", import.meta.url), "utf8"),
  ],
]);

const shown = [];
const navigationErrors = [];
const listeners = new Map();
let watched;
let cleaned = false;
const watcher = {
  onDidChange: (fn) => subscribe("change", fn),
  onDidCreate: (fn) => subscribe("create", fn),
  onDidDelete: (fn) => subscribe("delete", fn),
  dispose: () => {
    cleaned = true;
  },
};
const vscode = {
  Uri: { joinPath: (base, ...parts) => uri(posix.join(base.path, ...parts)) },
  RelativePattern: class {
    constructor(base, pattern) {
      Object.assign(this, { base, pattern });
    }
  },
  Range: class {
    constructor(start, end) {
      Object.assign(this, { start, end });
    }
  },
  ViewColumn: { Beside: -2 },
  workspace: {
    createFileSystemWatcher: (pattern) => {
      watched = pattern;
      return watcher;
    },
    getConfiguration: () => ({ get: () => undefined }),
    decode: async (bytes) => new TextDecoder().decode(bytes),
    fs: {
      readFile: async ({ path }) => {
        if (!files.has(path)) throw new Error("File not found");
        return new TextEncoder().encode(files.get(path));
      },
    },
    textDocuments: [],
    findFiles: async (pattern) => (pattern.endsWith("up.sql") ? [workspaceSource] : []),
    openTextDocument: async (input) => ({
      uri: input.path ? input : uri("/untitled"),
      getText: () => (input.path ? files.get(input.path) : input.content),
      positionAt: (offset) => offset,
    }),
  },
  window: {
    showTextDocument: async (document, options) => {
      shown.push({ document, options });
    },
    async showErrorMessage(message) {
      navigationErrors.push(message);
    },
  },
};

function subscribe(name, fn) {
  listeners.set(name, fn);
  return { dispose: () => listeners.delete(name) };
}

async function loadEditorModule(entryPoint, mocks) {
  const result = await build({
    entryPoints: [entryPoint],
    bundle: true,
    write: false,
    format: "cjs",
    platform: "node",
    external: Object.keys(mocks),
  });
  const require = createRequire(import.meta.url);
  const module = { exports: {} };
  const load = compileFunction(result.outputFiles[0].text, ["require", "module", "exports"]);
  load(
    (name) => mocks[name] ?? require(name),
    module,
    module.exports,
  );
  return module.exports;
}

const { PRISM_EDITOR, PrismEditor } = await loadEditorModule("editors/vscode/prism-editor.ts", {
  vscode,
});
const manifest = JSON.parse(
  await readFile(new URL("../editors/vscode/package.json", import.meta.url), "utf8"),
);
assert.deepEqual(manifest.contributes.customEditors, [
  {
    viewType: PRISM_EDITOR,
    displayName: "postgres-viz",
    selector: [{ filenamePattern: "*.pgviz.json" }],
    priority: "default",
  },
]);

const sent = [];
let delaySnapshot;
const panel = {
  webview: {
    asWebviewUri: (local) => `webview:${local.path}`,
    cspSource: "webview:",
    onDidReceiveMessage: (fn) => subscribe("message", fn),
    async postMessage(message) {
      sent.push(message);
      if (message.type === "snapshot") await delaySnapshot?.();
      return true;
    },
  },
  onDidDispose: (fn) => subscribe("dispose", fn),
};
const editor = new PrismEditor(assets);
await editor.resolveCustomEditor(editor.openCustomDocument(file), panel);
assert.equal(watched, undefined);
assert.match(panel.webview.html, /Content-Security-Policy/);
assert.match(panel.webview.html, /webview:\/extension\/dist\/viewer\/main\.js/);
assert.match(panel.webview.html, /webview:\/extension\/dist\/viewer\/style\.css/);
assert.deepEqual(sent, []);

files.set(file.path, JSON.stringify(snapshot));
await listeners.get("message")({ type: "ready" });
assert.equal(watched.base.path, "/space folder");
assert.equal(watched.pattern, "*");
const originalRevision = sent[0].revision;
assert(Number.isInteger(originalRevision));
assert.deepEqual(sent, [
  { type: "snapshot", snapshot, preserveSelection: true, revision: originalRevision },
]);
const clickEvidence = (evidenceId, revision = originalRevision) =>
  listeners.get("message")({ type: "openEvidence", evidenceId, revision });
await clickEvidence("proof");
assert.equal(shown[0].document.uri, workspaceSource);
assert.equal(shown[0].options.selection.start, "-- migration\n".length + evidence.start);
await clickEvidence(definitionEvidence.id);
assert.equal(shown[1].document.uri, workspaceSource);
assert.deepEqual(
  shown[1].options.selection,
  new vscode.Range("-- migration\n".length, "-- migration\n".length + sql.length),
);
files.set(workspaceSource.path, "-- unrelated migration");
await clickEvidence("proof");
assert.equal(shown[2].document.getText(), sql);
assert.equal(shown[2].options.selection.start, evidence.start);
await clickEvidence(definitionEvidence.id);
assert.equal(shown[3].document.getText(), sql);
assert.deepEqual(shown[3].options.selection, new vscode.Range(0, sql.length));

async function expectCapturedEvidence(context) {
  const count = shown.length;
  await clickEvidence(evidence.id);
  assert.equal(shown.length, count + 1, context);
  assert.equal(shown.at(-1).document.uri.path, "/untitled", context);
  assert.equal(shown.at(-1).document.getText(), sql);
  assert.deepEqual(shown.at(-1).options.selection, new vscode.Range(evidence.start, evidence.end));
}

files.set(workspaceSource.path, `${sql}\n${sql}`);
await expectCapturedEvidence("duplicate definition in one file");

files.set(workspaceSource.path, sql);
const findFiles = vscode.workspace.findFiles;
const otherSource = uri("/space folder/schema.hcl");
files.set(otherSource.path, 'view "inventory" { as = "' + sql + '" }');
vscode.workspace.findFiles = async (pattern) =>
  pattern.endsWith("*.hcl") ? [otherSource] : findFiles(pattern);
await expectCapturedEvidence("duplicate definition across SQL and HCL files");

vscode.workspace.findFiles = findFiles;
vscode.workspace.textDocuments.push({
  uri: workspaceSource,
  getText: () => "-- unsaved changes",
});
await expectCapturedEvidence("the definition changed in an unsaved buffer");
vscode.workspace.textDocuments.pop();

vscode.workspace.findFiles = async (pattern) => {
  if (pattern.endsWith("*.hcl")) throw new Error("Workspace search unavailable");
  return findFiles(pattern);
};
await expectCapturedEvidence("workspace search failed");
assert.deepEqual(navigationErrors, []);
vscode.workspace.findFiles = findFiles;

files.delete(file.path);
listeners.get("delete")(file);
const published = Promise.withResolvers();
const delivered = Promise.withResolvers();
delaySnapshot = () => {
  published.resolve();
  return delivered.promise;
};
const updatedSQL = sql + " -- recaptured";
files.set(
  file.path,
  JSON.stringify({
    ...snapshot,
    database: "regenerated",
    definitions: [{ ownerId: "inventory", sql: updatedSQL }],
  }),
);
listeners.get("create")(file);
listeners.get("change")(uri("/space folder/unrelated"));
await published.promise;
assert.equal(sent.length, 2);
assert.equal(sent[1].snapshot.database, "regenerated");
assert.equal(sent[1].preserveSelection, true);
assert(Number.isInteger(sent[1].revision));
assert.notEqual(sent[1].revision, originalRevision);
const beforeStaleClick = shown.length;
await clickEvidence(evidence.id);
assert.equal(shown.length, beforeStaleClick, "Delayed refresh should ignore stale evidence");
delivered.resolve();
delaySnapshot = undefined;
await clickEvidence(evidence.id, sent[1].revision);
assert.equal(shown.at(-1).document.getText(), updatedSQL);

await test("Open SQL only publishes the latest valid navigation for a panel", async () => {
  const revision = sent[1].revision;
  files.set(workspaceSource.path, updatedSQL);
  const findFiles = vscode.workspace.findFiles;
  const delayed = Promise.withResolvers();
  const started = Promise.withResolvers();
  vscode.workspace.findFiles = async (pattern) => {
    if (pattern.endsWith("up.sql")) {
      vscode.workspace.findFiles = findFiles;
      started.resolve();
      await delayed.promise;
    }
    return findFiles(pattern);
  };
  const count = shown.length;
  const earlier = clickEvidence(evidence.id, revision);
  await started.promise;
  await clickEvidence(definitionEvidence.id, revision);
  delayed.resolve();
  await earlier;
  assert.equal(shown.length, count + 1);
  assert.equal(shown.at(-1).document.uri, workspaceSource);
  assert.deepEqual(shown.at(-1).options.selection, new vscode.Range(0, updatedSQL.length));
});

await test("Open SQL ignores stale clicks and pending navigation after refresh or disposal", async () => {
  const openTextDocument = vscode.workspace.openTextDocument;
  try {
    for (const invalidation of ["stale click", "refresh", "dispose"]) {
      const count = shown.length;
      const started = Promise.withResolvers();
      const delayed = Promise.withResolvers();
      const revision = sent.at(-1).revision;
      files.set(workspaceSource.path, "-- unrelated migration");
      vscode.workspace.openTextDocument = async (input) => {
        assert.equal(input.language, "sql");
        started.resolve();
        await delayed.promise;
        if (invalidation === "dispose") throw new Error("Untitled document failed to open");
        return openTextDocument(input);
      };
      const earlier = clickEvidence(evidence.id, revision);
      await started.promise;
      if (invalidation === "stale click") {
        await clickEvidence(evidence.id, revision - 1);
        await clickEvidence("missing proof", revision);
      } else if (invalidation === "refresh") {
        listeners.get("change")(file);
      } else {
        listeners.get("dispose")();
      }
      delayed.resolve();
      await earlier;
      if (invalidation === "refresh") {
        await listeners.get("message")({ type: "ready" });
      }
      assert.equal(shown.length, count + Number(invalidation === "stale click"), invalidation);
      if (invalidation === "stale click") {
        assert.equal(shown.at(-1).document.uri.path, "/untitled");
      }
      assert.deepEqual(navigationErrors, [], invalidation);
    }
  } finally {
    vscode.workspace.openTextDocument = openTextDocument;
    await editor.resolveCustomEditor(editor.openCustomDocument(file), panel);
    await listeners.get("message")({ type: "ready" });
  }
});

const beforeInvalidSnapshot = sent.length;
files.set(file.path, JSON.stringify({ ...snapshot, version: 2 }));
listeners.get("change")(file);
await setTimeout(150);
assert.equal(sent[beforeInvalidSnapshot].type, "error");
assert.match(sent[beforeInvalidSnapshot].message, /unsupported version 2/);
listeners.get("change")(file);
listeners.get("dispose")();
assert.equal(cleaned, true);
assert.equal(listeners.has("change"), false);
await setTimeout(150);
assert.equal(sent.length, beforeInvalidSnapshot + 1);

await test("Open SQL navigation stays valid when another panel opens evidence", async () => {
  files.set(file.path, JSON.stringify(snapshot));
  files.set(workspaceSource.path, sql);
  const panels = [];
  for (let i = 0; i < 2; i++) {
    let receive;
    let dispose;
    let revision;
    await editor.resolveCustomEditor(editor.openCustomDocument(file), {
      webview: {
        ...panel.webview,
        onDidReceiveMessage: (fn) => {
          receive = fn;
          return { dispose() {} };
        },
        postMessage: (message) => {
          revision = message.revision;
          return true;
        },
      },
      onDidDispose: (fn) => {
        dispose = fn;
      },
    });
    await receive({ type: "ready" });
    panels.push({
      click: (evidenceId) => receive({ type: "openEvidence", evidenceId, revision }),
      dispose,
    });
  }
  const findFiles = vscode.workspace.findFiles;
  const delayed = Promise.withResolvers();
  const started = Promise.withResolvers();
  vscode.workspace.findFiles = async (pattern) => {
    if (pattern.endsWith("up.sql")) {
      vscode.workspace.findFiles = findFiles;
      started.resolve();
      await delayed.promise;
    }
    return findFiles(pattern);
  };
  try {
    const count = shown.length;
    const earlier = panels[0].click(evidence.id);
    await started.promise;
    await panels[1].click(definitionEvidence.id);
    delayed.resolve();
    await earlier;
    assert.deepEqual(
      shown.slice(count).map(({ options }) => options.selection),
      [new vscode.Range(0, sql.length), new vscode.Range(evidence.start, evidence.end)],
    );
  } finally {
    vscode.workspace.findFiles = findFiles;
    for (const { dispose } of panels) dispose();
  }
});

console.log(
  "VS Code provider loaded the viewer, refreshed snapshots, and opened verified evidence",
);

await test("Remote snapshots register one watcher across webview reloads", async () => {
  watched = undefined;
  const remote = { ...file, scheme: "vscode-remote" };
  await editor.resolveCustomEditor(editor.openCustomDocument(remote), panel);
  try {
    assert.equal(watched, undefined);
    await listeners.get("message")({ type: "ready" });
    const first = watched;
    assert.equal(first.base.path, "/space folder");
    await listeners.get("message")({ type: "ready" });
    assert.equal(watched, first);
  } finally {
    listeners.get("dispose")();
  }
});

await test("Snapshot watchers match the live file across alternate spelling and replacement", async () => {
  const directory = await disk.mkdtemp(posix.join(await disk.realpath(tmpdir()), "pgviz-watcher-"));
  const storedPath = posix.join(directory, "Café.pgviz.json");
  const alias = posix.join(directory, "cafe\u0301.pgviz.json");
  const replacement = posix.join(directory, "replacement");
  await writeFile(storedPath, JSON.stringify(snapshot));
  const stored = uri(storedPath);
  const opened = uri(alias);
  const readSnapshotFile = vscode.workspace.fs.readFile;
  const sameEntry = await disk.realpath(alias).then(() => true, () => false);
  if (!sameEntry) await writeFile(alias, JSON.stringify(snapshot));
  try {
    vscode.workspace.fs.readFile = (target) =>
      target.path.startsWith(directory) ? readFile(target.fsPath) : readSnapshotFile(target);
    await editor.resolveCustomEditor(editor.openCustomDocument(opened), panel);
    await listeners.get("message")({ type: "ready" });
    const count = sent.length;
    await disk.link(alias, replacement);
    listeners.get("change")(uri(replacement));
    await setTimeout(200);
    assert.equal(sent.length, count, "a different directory entry must not refresh");
    await disk.unlink(replacement);
    await writeFile(replacement, JSON.stringify({ ...snapshot, database: "replacement" }));
    await disk.rename(replacement, storedPath);
    listeners.get("change")(stored);
    await setTimeout(200);
    assert.equal(sent.length, count + Number(sameEntry));
    if (sameEntry) assert.equal(sent.at(-1).snapshot.database, "replacement");

    await disk.unlink(sameEntry ? storedPath : alias);
    listeners.get("delete")(sameEntry ? stored : opened);
    await setTimeout(200);
    assert.equal(sent.at(-1).type, "error");
    const afterDelete = sent.length;
    await writeFile(sameEntry ? storedPath : alias, JSON.stringify({ ...snapshot, database: "latest" }));
    listeners.get("create")(sameEntry ? stored : opened);
    await disk.unlink(sameEntry ? storedPath : alias);
    listeners.get("delete")(sameEntry ? stored : opened);
    await writeFile(sameEntry ? storedPath : alias, JSON.stringify({ ...snapshot, database: "rapid replacement" }));
    listeners.get("create")(sameEntry ? stored : opened);
    listeners.get("change")(uri(replacement));
    await setTimeout(200);
    assert.equal(sent.length, afterDelete + 1);
    assert.equal(sent.at(-1).snapshot.database, "rapid replacement");
  } finally {
    listeners.get("dispose")?.();
    vscode.workspace.fs.readFile = readSnapshotFile;
    await disk.rm(directory, { recursive: true, force: true });
  }
});

await test("Snapshot watchers follow file and directory symlink retargeting", async () => {
  const directory = await disk.mkdtemp(posix.join(tmpdir(), "pgviz-target-watch-"));
  const root = await disk.realpath(directory);
  const linkPath = posix.join(root, "current.pgviz.json");
  const target = posix.join(root, "first", "snapshot.pgviz.json");
  const nextTarget = posix.join(root, "second", "snapshot.pgviz.json");
  const replacement = posix.join(root, "replacement");
  const watches = new Map();
  const savedWatch = vscode.workspace.createFileSystemWatcher;
  const savedRead = vscode.workspace.fs.readFile;
  const savedUriFile = vscode.Uri.file;
  vscode.Uri.file = uri;
  vscode.workspace.fs.readFile = (file) =>
    file.path === linkPath ? readFile(file.fsPath) : savedRead(file);
  vscode.workspace.createFileSystemWatcher = ({ base }) => {
    const callbacks = {};
    assert.ok(!watches.has(base.fsPath));
    watches.set(base.fsPath, callbacks);
    const register = (event) => (fn) => {
      callbacks[event] = fn;
      return { dispose: () => delete callbacks[event] };
    };
    return {
      onDidChange: register("change"),
      onDidCreate: register("create"),
      onDidDelete: register("delete"),
      dispose: () => watches.delete(base.fsPath),
    };
  };
  const emit = (event, path) => watches.get(dirname(path))?.[event]?.(uri(path));
  const replace = async (path, database, event = "change") => {
    await writeFile(replacement, JSON.stringify({ ...snapshot, database }));
    await disk.rename(replacement, path);
    emit(event, path);
  };
  try {
    await disk.mkdir(dirname(target));
    await disk.mkdir(dirname(nextTarget));
    await replace(target, "original target");
    await disk.symlink(target, linkPath);
    await editor.resolveCustomEditor(editor.openCustomDocument(uri(linkPath)), panel);
    await listeners.get("message")({ type: "ready" });
    assert.equal(sent.at(-1).snapshot.database, "original target");

    await replace(target, "atomic replacement");
    await setTimeout(200);
    assert.equal(sent.at(-1).snapshot.database, "atomic replacement");
    await disk.unlink(target);
    emit("delete", target);
    await setTimeout(200);
    assert.equal(sent.at(-1).type, "error");
    await replace(target, "recreated target", "create");
    await setTimeout(200);
    assert.equal(sent.at(-1).snapshot.database, "recreated target");

    await disk.symlink(posix.relative(root, nextTarget), replacement);
    await disk.rename(replacement, linkPath);
    emit("change", linkPath);
    await setTimeout(200);
    assert.equal(sent.at(-1).type, "error");
    await replace(nextTarget, "new target", "create");
    await setTimeout(200);
    assert.equal(sent.at(-1).snapshot?.database, "new target");
    assert.deepEqual([...watches.keys()], [root, dirname(nextTarget)]);
    await replace(nextTarget, "new target replacement");
    await setTimeout(200);
    assert.equal(sent.at(-1).snapshot.database, "new target replacement");
    let count = sent.length;
    await replace(posix.join(dirname(nextTarget), "unrelated.pgviz.json"), "unrelated");
    await setTimeout(200);
    assert.equal(sent.length, count);

    const store = posix.join(root, "store");
    const intermediate = posix.join(store, "current");
    const retarget = async (target) => {
      await disk.symlink(target, replacement, "dir");
      await disk.rename(replacement, intermediate);
      emit("change", intermediate);
      await setTimeout(200);
    };
    await disk.mkdir(store);
    await disk.symlink("../first", intermediate, "dir");
    await disk.symlink(posix.join(intermediate, "snapshot.pgviz.json"), replacement);
    await disk.rename(replacement, linkPath);
    emit("change", linkPath);
    await setTimeout(200);
    assert.equal(sent.at(-1).snapshot?.database, "recreated target");

    await retarget("../second");
    assert.equal(sent.at(-1).snapshot?.database, "new target replacement");
    assert.deepEqual(new Set(watches.keys()), new Set([root, store, dirname(nextTarget)]));
    await replace(nextTarget, "intermediate retarget updated");
    await setTimeout(200);
    assert.equal(sent.at(-1).snapshot?.database, "intermediate retarget updated");
    count = sent.length;
    await replace(target, "obsolete target");
    await replace(posix.join(store, "unrelated"), "unrelated");
    await setTimeout(240);
    assert.equal(sent.length, count);

    await retarget("missing");
    assert.equal(sent.at(-1).type, "error");
    assert.deepEqual(new Set(watches.keys()), new Set([root, store]));
    const missing = posix.join(store, "missing");
    await disk.mkdir(missing);
    await replace(posix.join(missing, "snapshot.pgviz.json"), "recovered target");
    emit("create", missing);
    await setTimeout(200);
    assert.equal(sent.at(-1).snapshot?.database, "recovered target");
    await retarget("current");
    assert.equal(sent.at(-1).type, "error");
    assert.deepEqual(new Set(watches.keys()), new Set([root, store]));
    await retarget("../second");
    assert.equal(sent.at(-1).snapshot?.database, "intermediate retarget updated");
  } finally {
    listeners.get("dispose")?.();
    vscode.workspace.createFileSystemWatcher = savedWatch;
    vscode.workspace.fs.readFile = savedRead;
    vscode.Uri.file = savedUriFile;
    await disk.rm(directory, { recursive: true, force: true });
  }
  assert.equal(watches.size, 0);
});

const launches = [];
let behavior;
const impactLaunches = [];
let impactBehavior;
const childProcess = {
  spawn(executable, args, options) {
    const child = new EventEmitter();
    launches.push({ executable, args, options, child });
    void behavior(child, args[2], options);
    return child;
  },
  execFile(executable, args, options, callback) {
    impactLaunches.push({ executable, args, options });
    impactBehavior(options, callback);
  },
};
const { captureSnapshot } = await loadEditorModule("editors/vscode/capture.ts", {
  "node:child_process": childProcess,
});
const executable = "/extension with spaces/dist/postgres-viz";
const connection = "postgresql://user:test-password@localhost/database";
const configuration = {
  schemas: ["Mixed Case", "-leading-dash"],
  excludeSchemas: ["unused.schema"],
  includeFks: false,
};

behavior = async (child, output) => {
  await writeFile(output, JSON.stringify(snapshot));
  child.emit("close", 0);
};
assert.deepEqual(
  await captureSnapshot(executable, connection, configuration, new AbortController().signal),
  snapshot,
);
const first = launches[0];
const outputPath = first.args[2];
assert.equal(first.executable, executable);
assert.deepEqual(first.args, [
  "scan",
  "--out",
  outputPath,
  "--schema",
  "Mixed Case",
  "--schema",
  "-leading-dash",
  "--exclude-schema",
  "unused.schema",
  "--no-fks",
]);
assert.equal(first.options.env.DATABASE_URL, connection);
assert.equal(first.options.shell, undefined);
assert.equal(first.options.windowsHide, true);
assert.ok(!first.args.join(" ").includes(connection));
await assert.rejects(stat(dirname(outputPath)), { code: "ENOENT" });

behavior = (child) => {
  queueMicrotask(() => {
    child.emit("error", Object.assign(new Error("spawn failed"), { code: "ENOENT" }));
    child.emit("close", -2);
  });
};
await assert.rejects(
  captureSnapshot(executable, connection, configuration, new AbortController().signal),
  /Reinstall/,
);
await assert.rejects(stat(dirname(launches.at(-1).args[2])), { code: "ENOENT" });

behavior = (child) => queueMicrotask(() => child.emit("close", 1));
await assert.rejects(
  captureSnapshot(executable, connection, configuration, new AbortController().signal),
  (error) => {
    assert.match(error.message, /exit code 1/);
    assert.ok(!error.message.includes(connection));
    return true;
  },
);
await assert.rejects(stat(dirname(launches.at(-1).args[2])), { code: "ENOENT" });

behavior = async (child, output) => {
  await writeFile(output, "{}");
  child.emit("close", 0);
};
await assert.rejects(
  captureSnapshot(executable, connection, configuration, new AbortController().signal),
  /Invalid snapshot/,
);

const cancelled = new AbortController();
behavior = (child, _output, { signal }) => {
  signal.addEventListener(
    "abort",
    () => {
      child.emit("error", Object.assign(new Error("aborted"), { code: "ABORT_ERR" }));
      queueMicrotask(() => child.emit("close", null, "SIGTERM"));
    },
    { once: true },
  );
  queueMicrotask(() => cancelled.abort());
};
await assert.rejects(captureSnapshot(executable, connection, configuration, cancelled.signal), {
  name: "AbortError",
});
assert.equal(launches.at(-1).options.signal, cancelled.signal);
await assert.rejects(stat(dirname(launches.at(-1).args[2])), { code: "ENOENT" });

console.log(
  "VS Code capture used the packaged CLI, validated output, and cleaned up after failure or cancellation",
);

const commands = new Map();
const executed = [];
const errors = [];
const renames = [];
const subscription = { dispose() {} };
const exportFile = uri("/space folder/export.pgviz.json");
const refreshedFile = uri("/space folder/refresh.pgviz.json");
const importedFile = uri("/space folder/imported.pgviz.json");
const workspaceFolder = uri("/space folder");
const workspaceState = new Map();
const key = "postgresViz.connectionString:" + workspaceFolder.toString();
const secrets = new Map([[key, connection]]);
let output = file;
let cancellation;
let cancelProgress;
let cancellationDisposed;
let saveDialogs = 0;
let inputValues = [];
let quickPickLabels = [];
const settings = { schemas: ["configured"], excludeSchemas: [], includeForeignKeys: false };
const diskRoot = await disk.mkdtemp(posix.join(tmpdir(), "postgres-viz-refresh-test-"));
process.on("exit", () => rmSync(diskRoot, { recursive: true, force: true }));
const onDisk = (target) =>
  Object.assign(target, {
    scheme: "file",
    fsPath: posix.join(diskRoot, posix.basename(target.path)),
  });
for (const target of [file, refreshedFile, importedFile, exportFile]) onDisk(target);
vscode.Uri.joinPath = (base, ...parts) => onDisk(uri(posix.join(base.path, ...parts)));
vscode.Uri.file = (path) => ({ ...uri(path), scheme: "file", fsPath: path });
let beforeDisplace;
let afterDisplace;
let allowHardLinks = true;
let failPublish = false;

class TabInputCustom {
  uri = file;
  viewType = PRISM_EDITOR;
}
Object.assign(vscode, {
  TabInputCustom,
  ProgressLocation: { Notification: 15 },
  commands: {
    registerCommand(id, fn) {
      commands.set(id, fn);
      return subscription;
    },
    executeCommand: async (...args) => executed.push(args),
  },
});
Object.assign(vscode.window, {
  registerCustomEditorProvider: () => subscription,
  tabGroups: { activeTabGroup: { activeTab: { input: new TabInputCustom() } } },
  showSaveDialog: async () => {
    saveDialogs++;
    return output;
  },
  showInputBox: async () => inputValues.shift(),
  showQuickPick: async (items) => {
    const label = quickPickLabels.shift();
    return items.find((item) => (item.label ?? item) === label);
  },
  showErrorMessage: async (message) => errors.push(message),
  showInformationMessage: async () => {},
  async withProgress(_options, task) {
    cancellation = { isCancellationRequested: false };
    cancellation.onCancellationRequested = (listener) => {
      cancelProgress = () => {
        cancellation.isCancellationRequested = true;
        listener();
      };
      return {
        dispose: () => {
          cancellationDisposed = true;
        },
      };
    };
    cancellationDisposed = false;
    return task({}, cancellation);
  },
});
Object.assign(vscode.workspace, {
  workspaceFolders: [{ uri: workspaceFolder }],
  getConfiguration: (_section, scope) => {
    assert.ok([file, refreshedFile, importedFile].includes(scope));
    return { get: (name) => settings[name] };
  },
});
let lastWrite;
Object.assign(vscode.workspace.fs, {
  async readFile(target) {
    try {
      return await readFile(target.fsPath);
    } catch (error) {
      if (error.code === "ENOENT") error.code = "FileNotFound";
      throw error;
    }
  },
  async writeFile(target, bytes) {
    lastWrite = bytes;
    await writeFile(target.fsPath, bytes);
  },
  async rename(from, to, options) {
    renames.push({ from, to, options });
    if (options.overwrite) await disk.rename(from.fsPath, to.fsPath);
    else {
      await disk.link(from.fsPath, to.fsPath);
      await disk.unlink(from.fsPath);
    }
  },
  async delete(target) {
    await disk.unlink(target.fsPath);
  },
});

const { activate } = await loadEditorModule("editors/vscode/extension.ts", {
  vscode,
  "node:child_process": childProcess,
  "node:fs/promises": {
    ...disk,
    async rename(from, to) {
      await beforeDisplace?.(from);
      await disk.rename(from, to);
      if (from === file.fsPath) await afterDisplace?.(to);
    },
    async link(from, to) {
      if (!allowHardLinks) throw Object.assign(new Error("unsupported"), { code: "ENOTSUP" });
      if (failPublish && from.endsWith(".tmp")) throw new Error("link failed");
      await disk.link(from, to);
    },
  },
});
const extensionContext = {
  extensionUri: uri("/extension with spaces"),
  asAbsolutePath: (relative) => "/extension with spaces/" + relative,
  subscriptions: [],
  workspaceState: {
    get: (id) => workspaceState.get(id),
    update: async (id, value) => workspaceState.set(id, value),
  },
  secrets: {
    get: async (id) => secrets.get(id),
    store: async (id, value) => secrets.set(id, value),
    delete: async (id) => secrets.delete(id),
  },
};
activate(extensionContext);

await test("VS Code runs offline column impact from an editable selection", async () => {
  const savedInputBox = vscode.window.showInputBox;
  const savedShowDocument = vscode.window.showTextDocument;
  const databaseUrl = process.env.DATABASE_URL;
  const selection = {};
  const selectedFile = uri("/space folder/local copy.pgviz.json");
  const original = 'billing."Invoices"."Total Amount"';
  const edited = 'billing."Invoices"."Net Amount"';
  let pickerCalls = 0;
  let selected = [selectedFile];
  const opened = [];
  const errorCount = errors.length;
  process.env.DATABASE_URL = connection;
  vscode.window.activeTextEditor = {
    selection,
    document: {
      getText(range) {
        assert.equal(range, selection);
        return `  ${original}\n`;
      },
    },
  };
  vscode.window.showOpenDialog = async (options) => {
    pickerCalls++;
    assert.equal(options.canSelectMany, false);
    return selected;
  };
  vscode.window.showTextDocument = async (document) => {
    opened.push(document);
  };
  try {
    const command = "postgresViz.columnImpact";
    assert.ok(manifest.contributes.commands.some((item) => item.command === command));
    const impact = commands.get(command);
    assert.equal(typeof impact, "function");
    vscode.window.showInputBox = async (options) => {
      assert.equal(options.value, original);
      return ` ${edited} `;
    };
    const output = "Impact for selected column\n";
    impactBehavior = (_options, callback) => callback(null, output, "");
    await impact();
    assert.equal(pickerCalls, 1);
    assert.equal(impactLaunches.length, 1);
    const launched = impactLaunches[0];
    const binary = process.platform === "win32" ? "postgres-viz.exe" : "postgres-viz";
    assert.equal(launched.executable, `/extension with spaces/dist/${binary}`);
    assert.deepEqual(launched.args, [
      "impact",
      "--file",
      selectedFile.fsPath,
      `--column=${edited}`,
    ]);
    assert.equal(launched.options.shell, undefined);
    assert.equal(launched.options.env.DATABASE_URL, undefined);
    assert.equal(cancellationDisposed, true);
    assert.equal(opened[0].uri.path, "/untitled");
    assert.equal(opened[0].getText(), output);

    vscode.window.showInputBox = async () => undefined;
    await impact();
    assert.equal(pickerCalls, 1);
    vscode.window.showInputBox = async () => edited;
    selected = undefined;
    await impact();
    selected = [{ ...selectedFile, scheme: "vscode-remote" }];
    await impact();
    assert.equal(impactLaunches.length, 1);
    assert.match(errors.pop(), /local .*\.pgviz\.json/i);

    selected = [selectedFile];
    impactBehavior = ({ signal }, callback) => {
      signal.addEventListener("abort", () => callback(new Error("aborted"), "", ""));
      cancelProgress();
    };
    await impact();
    assert.equal(impactLaunches.at(-1).options.signal.aborted, true);
    assert.equal(cancellationDisposed, true);
    assert.equal(opened.length, 1);
    assert.equal(errors.length, errorCount);

    impactBehavior = (_options, callback) =>
      callback(
        Object.assign(new Error("opaque command failure"), { code: 1 }),
        "",
        "column not found",
      );
    await impact();
    assert.match(errors.pop(), /column not found/);
    assert.equal(opened.length, 1);
  } finally {
    vscode.window.showInputBox = savedInputBox;
    vscode.window.showTextDocument = savedShowDocument;
    delete vscode.window.activeTextEditor;
    delete vscode.window.showOpenDialog;
    if (databaseUrl === undefined) delete process.env.DATABASE_URL;
    else process.env.DATABASE_URL = databaseUrl;
  }
});

quickPickLabels = ["Add connection"];
const savedInputBox = vscode.window.showInputBox;
let validateConnection;
vscode.window.showInputBox = async (options) => {
  validateConnection = options.validateInput;
};
await commands.get("postgresViz.connectionMenu")();
vscode.window.showInputBox = savedInputBox;
assert.equal(validateConnection("postgresql://localhost:5432,localhost:5433/shop"), undefined);
assert.equal(validateConnection("postgres://db/shop"), undefined);
for (const invalid of ["POSTGRESQL://db/shop", "postgres://db:bad/shop", "not a URL"]) {
  assert.match(validateConnection(invalid), /connection URL/);
}

behavior = async (child, destination) => {
  await writeFile(destination, JSON.stringify(snapshot));
  child.emit("close", 0);
};
await commands.get("postgresViz.load")();
assert.deepEqual(errors, []);
const name = process.platform === "win32" ? "postgres-viz.exe" : "postgres-viz";
assert.equal(launches.at(-1).executable, "/extension with spaces/dist/" + name);
assert.equal(launches.at(-1).options.env.DATABASE_URL, connection);
assert.deepEqual(launches.at(-1).args.slice(3), ["--schema", "configured", "--no-fks"]);
assert.deepEqual(executed, [["vscode.openWith", file, PRISM_EDITOR]]);
assert.equal(renames.length, 0);
assert.equal(cancellationDisposed, true);
const snapshotText = (target) => readFile(target.fsPath, "utf8");
const capturedBytes = lastWrite;
assert.equal(await snapshotText(file), JSON.stringify(snapshot) + "\n");

behavior = (child, _destination, { signal }) => {
  signal.addEventListener("abort", () => child.emit("close", null, "SIGTERM"), { once: true });
  queueMicrotask(cancelProgress);
};
await commands.get("postgresViz.refreshGraph")();
assert.equal(launches.at(-1).options.signal.aborted, true);
assert.equal(cancellationDisposed, true);
assert.deepEqual(errors, []);
assert.equal(renames.length, 0);

behavior = (child) => queueMicrotask(() => child.emit("close", 1));
await commands.get("postgresViz.refreshGraph")();
assert.match(errors[0], /exit code 1/);
assert.equal(renames.length, 0);
assert.deepEqual(JSON.parse(await snapshotText(file)), snapshot);

await writeFile(file.fsPath, "edited after capture");
output = exportFile;
await commands.get("postgresViz.exportGraphJson")();
assert.equal(renames.length, 0);
assert.equal(lastWrite, capturedBytes, "export reuses the successful capture's bytes");
assert.equal(await snapshotText(exportFile), JSON.stringify(snapshot) + "\n");
await writeFile(file.fsPath, capturedBytes);

const refresh = commands.get("postgresViz.refreshGraph");
const newCapture = { ...snapshot, capturedAt: "2026-01-02T00:00:00Z" };
const completeCapture = async (child, destination) => {
  await writeFile(destination, JSON.stringify(newCapture));
  child.emit("close", 0);
};
behavior = completeCapture;
await refresh();
assert.equal(saveDialogs, 2);
assert.deepEqual(JSON.parse(await snapshotText(file)), newCapture);
assert.equal(executed.length, 1);
const originalBytes = await snapshotText(file);

const filesystem = vscode.workspace.fs;
const readSnapshotFile = filesystem.readFile.bind(filesystem);
let reads = 0;
const edited = "concurrent editor bytes";
filesystem.readFile = async (target) => {
  const result = await readSnapshotFile(target);
  if (target.path === file.path && ++reads === 2) await writeFile(target.fsPath, edited);
  return result;
};
await refresh();
filesystem.readFile = readSnapshotFile;
assert.equal(await snapshotText(file), edited, "refresh preserves an edit after the digest read");
await writeFile(file.fsPath, originalBytes);

let backup;
afterDisplace = async (path) => {
  backup = path;
  await writeFile(file.fsPath, edited);
};
await refresh();
assert.equal(await snapshotText(file), edited);
assert.equal(await readFile(backup, "utf8"), originalBytes);
assert.ok(errors.at(-1).includes(backup), "the error identifies the retained backup");
await disk.unlink(backup);
await disk.rmdir(dirname(backup));
await writeFile(file.fsPath, originalBytes);
// Resolve the current progress listener after displacement.
afterDisplace = () => cancelProgress();
const beforeCancellation = errors.length;
await refresh();
assert.equal(errors.length, beforeCancellation);
assert.equal(await snapshotText(file), originalBytes);
afterDisplace = undefined;
failPublish = true;
await refresh();
assert.match(errors.at(-1), /link failed/);
assert.equal(await snapshotText(file), originalBytes);
failPublish = false;

quickPickLabels = ["Add connection"];
const otherConnection = "postgresql://user:other-password@another-host/database";
inputValues = [otherConnection, "Other connection"];
await commands.get("postgresViz.connectionMenu")();
output = refreshedFile;
await refresh();
assert.equal(saveDialogs, 3, "switching profiles must open Save As even when database names match");
assert.equal(launches.at(-1).options.env.DATABASE_URL, otherConnection);
assert.deepEqual(executed.at(-1), ["vscode.openWith", refreshedFile, PRISM_EDITOR]);
assert.equal(await snapshotText(file), originalBytes);
assert.equal(await snapshotText(refreshedFile), originalBytes);

quickPickLabels = ["Default", "Use connection"];
await commands.get("postgresViz.connectionMenu")();
settings.excludeSchemas = ["private"];
await refresh();
assert.equal(saveDialogs, 4, "changing capture settings must open Save As");
assert.equal(await snapshotText(refreshedFile), originalBytes);
assert.deepEqual(launches.at(-1).args.slice(3), [
  "--schema",
  "configured",
  "--exclude-schema",
  "private",
  "--no-fks",
]);
assert.equal(await snapshotText(file), originalBytes);

const launchCount = launches.length;
output = file;
await refresh();
assert.equal(saveDialogs, 5);
assert.equal(launches.length, launchCount, "Save As must reject the original URI");
assert.match(errors.at(-1), /different file/i);
assert.equal(await snapshotText(file), originalBytes);

output = undefined;
await refresh();
assert.equal(saveDialogs, 6);
assert.equal(launches.length, launchCount);
assert.equal(await snapshotText(file), originalBytes);

output = refreshedFile;
behavior = (child) => queueMicrotask(() => child.emit("close", 1));
const renameCount = renames.length;
await refresh();
assert.equal(saveDialogs, 7);
assert.match(errors.at(-1), /exit code 1/);
assert.equal(renames.length, renameCount);
assert.equal(await snapshotText(file), originalBytes);

behavior = completeCapture;
settings.excludeSchemas = [];
const structuralBytes = JSON.stringify({ ...newCapture, definitions: [], evidence: [] });
await writeFile(file.fsPath, structuralBytes);
await refresh();
assert.equal(saveDialogs, 8, "replacing a known capture with a structural copy must open Save As");
assert.equal(await snapshotText(file), structuralBytes);

vscode.window.tabGroups.activeTabGroup.activeTab.input.uri = importedFile;
await writeFile(importedFile.fsPath, structuralBytes);
await refresh();
assert.equal(saveDialogs, 9, "an imported structural snapshot must open Save As");
assert.equal(await snapshotText(importedFile), structuralBytes);

vscode.window.tabGroups.activeTabGroup.activeTab.input.uri = file;
await writeFile(file.fsPath, originalBytes);
behavior = async (child, destination) => {
  await writeFile(file.fsPath, structuralBytes);
  return completeCapture(child, destination);
};
const beforeReplacement = renames.length;
await refresh();
assert.match(errors.at(-1), /snapshot changed during capture/i);
assert.equal(renames.length, beforeReplacement);
assert.equal(await snapshotText(file), structuralBytes);
assert.deepEqual(
  (await disk.readdir(diskRoot)).filter((name) => name.startsWith(".pgviz-")),
  [],
);

await writeFile(file.fsPath, originalBytes);
allowHardLinks = false;
behavior = completeCapture;
await refresh();
assert.equal(saveDialogs, 10, "filesystems without hard links use Save As");
assert.equal(await snapshotText(file), originalBytes);
assert.deepEqual(executed.at(-1), ["vscode.openWith", refreshedFile, PRISM_EDITOR]);

console.log(
  "VS Code capture commands refreshed matching files in place and preserved concurrent edits",
);

await test("Capture preserves a file created independently after Save As", async () => {
  allowHardLinks = true;
  output = importedFile;
  await disk.unlink(output.fsPath);
  const opened = executed.length;
  behavior = async (child, destination) => {
    await writeFile(output.fsPath, "independent", { flag: "wx" });
    await completeCapture(child, destination);
  };
  await commands.get("postgresViz.load")();
  assert.equal(await snapshotText(output), "independent");
  assert.equal(executed.length, opened);
  behavior = completeCapture;
  await commands.get("postgresViz.load")();
  assert.deepEqual(JSON.parse(await snapshotText(output)), newCapture);
  behavior = async (child, destination) => {
    await writeFile(output.fsPath, "edited after confirmation");
    await completeCapture(child, destination);
  };
  await commands.get("postgresViz.load")();
  behavior = completeCapture;
  assert.equal(await snapshotText(output), "edited after confirmation");
  assert.deepEqual(
    (await disk.readdir(diskRoot)).filter((name) => name.startsWith(".pgviz-")),
    [],
  );
  await disk.unlink(output.fsPath);
  allowHardLinks = false;
  await commands.get("postgresViz.load")();
  assert.deepEqual(JSON.parse(await snapshotText(output)), newCapture);
  allowHardLinks = true;
});

await test("Capture preserves existing relative and absolute destination symlinks", async () => {
  const target = posix.join(diskRoot, "target.pgviz.json");
  output = importedFile;
  await writeFile(target, "previous snapshot");
  for (const link of [posix.basename(target), target, "missing.pgviz.json"]) {
    await disk.unlink(output.fsPath);
    await disk.symlink(link, output.fsPath);
    const opened = executed.length;
    await commands.get("postgresViz.load")();
    assert.equal(await disk.readlink(output.fsPath), link);
    assert.equal(await readFile(target, "utf8"), "previous snapshot");
    assert.equal(executed.length, opened);
    assert.match(errors.at(-1), /symbolic link.*different file/i);
  }
  await disk.unlink(output.fsPath);
  await writeFile(output.fsPath, "previous snapshot");
  try {
    const replaceWithLink = async () => {
      await disk.unlink(output.fsPath);
      await disk.symlink(posix.basename(target), output.fsPath);
    };
    for (const duringRename of [false, true]) {
      if (duringRename) {
        beforeDisplace = replaceWithLink;
        behavior = completeCapture;
      } else {
        behavior = async (child, destination) => {
          await replaceWithLink();
          await completeCapture(child, destination);
        };
      }
      await commands.get("postgresViz.load")();
      assert.equal(await disk.readlink(output.fsPath), posix.basename(target));
      assert.match(errors.at(-1), /symbolic link.*different file/i);
      assert.deepEqual(
        (await disk.readdir(diskRoot)).filter((name) => name.startsWith(".pgviz-")),
        [],
      );
      await disk.unlink(output.fsPath);
      await writeFile(output.fsPath, "previous snapshot");
    }
  } finally {
    beforeDisplace = undefined;
    behavior = completeCapture;
    await disk.unlink(output.fsPath).catch(() => {});
    await writeFile(output.fsPath, "previous snapshot");
    await disk.unlink(target);
  }
});

await test("Refresh offers Save As for an unchanged snapshot moved behind a symlink", async () => {
  const target = posix.join(diskRoot, "archived.pgviz.json");
  const priorOutput = output;
  const dialogsBefore = saveDialogs;
  const errorsBefore = errors.length;
  const scansBefore = launches.length;
  await disk.rename(file.fsPath, target);
  try {
    await disk.symlink(posix.basename(target), file.fsPath);
    output = undefined;
    await refresh();
    assert.equal(saveDialogs, dialogsBefore + 1);
    assert.equal(errors.length, errorsBefore);
    assert.equal(launches.length, scansBefore);
    output = refreshedFile;
    await refresh();
    assert.equal(saveDialogs, dialogsBefore + 2);
    assert.equal(errors.length, errorsBefore);
    assert.equal(launches.length, scansBefore + 1);
    assert.deepEqual(executed.at(-1), ["vscode.openWith", refreshedFile, PRISM_EDITOR]);
    assert.equal(await disk.readlink(file.fsPath), posix.basename(target));
    assert.equal(await readFile(target, "utf8"), originalBytes);
    assert.equal(await snapshotText(refreshedFile), originalBytes);
  } finally {
    output = priorOutput;
    await disk.rename(target, file.fsPath);
  }
});

await test("Save As preserves provider edits after the final digest check", async () => {
  output = importedFile;
  const savedJoinPath = vscode.Uri.joinPath;
  output.scheme = "remote";
  vscode.Uri.joinPath = (base, ...parts) =>
    Object.assign(savedJoinPath(base, ...parts), { scheme: base.scheme });
  let destinationReads = 0;
  filesystem.readFile = async (target) => {
    const bytes = await readSnapshotFile(target);
    if (target === output && ++destinationReads === 2) await writeFile(target.fsPath, edited);
    return bytes;
  };
  try {
    await commands.get("postgresViz.load")();
    assert.equal(await snapshotText(output), edited);
  } finally {
    output.scheme = "file";
    filesystem.readFile = readSnapshotFile;
    vscode.Uri.joinPath = savedJoinPath;
  }
});

await test("saved workspace recovers folder-scoped profiles after reorder and restart", async () => {
  const sibling = uri("/other");
  vscode.workspace.workspaceFile = uri("/project.code-workspace");
  vscode.workspace.workspaceFolders = [{ uri: sibling }, { uri: workspaceFolder }];
  activate(extensionContext);
  await commands.get("postgresViz.connectionMenu")();
  vscode.workspace.workspaceFolders = [{ uri: sibling }];
  activate(extensionContext);
  const previous = launches.length;
  await commands.get("postgresViz.load")();
  assert.equal(launches.length, previous + 1);
  assert.equal(launches.at(-1).options.env.DATABASE_URL, connection);
  quickPickLabels = ["Other connection", "Use connection"];
  await commands.get("postgresViz.connectionMenu")();
  await commands.get("postgresViz.load")();
  assert.equal(launches.at(-1).options.env.DATABASE_URL, otherConnection);
});

for (const [scenario, title] of [
  ["added", "Capture recovers per-profile credentials after a saved workspace folder is added"],
  ["removed", "Capture leaves a removed folder's per-profile credential in its original scope"],
  ["missing", "Capture with missing active profile credentials leaves the environment database alone"],
  ["stable", "Capture prefers the stable workspace credential over a prior folder credential"],
]) {
  await test(
    title,
    async () => {
      const stateKey = "postgresViz.connectionProfiles";
      const workspace = uri("/profiles.code-workspace");
      const first = { name: "First", uri: workspaceFolder };
      const owner = { name: "Owner", uri: uri("/profile-owner") };
      const profile = { id: "profile", name: "Saved profile", createdAt: 1, updatedAt: 2 };
      const oldKey = `postgresViz.connectionProfile:${owner.uri.toString()}:${profile.id}`;
      const stableKey = `postgresViz.connectionProfile:${workspace.toString()}:${profile.id}`;
      const saved = {
        workspace: vscode.workspace.workspaceFile,
        folders: vscode.workspace.workspaceFolders,
        environment: process.env.DATABASE_URL,
      };
      vscode.workspace.workspaceFile = workspace;
      vscode.workspace.workspaceFolders = scenario === "removed" ? [first, owner] : [first];
      process.env.DATABASE_URL = "postgresql://env-host/environment";
      workspaceState.clear();
      workspaceState.set(stateKey, { profiles: [profile], activeId: profile.id });
      secrets.clear();
      if (scenario !== "missing") secrets.set(oldKey, connection);
      if (scenario === "stable") secrets.set(stableKey, otherConnection);
      activate(extensionContext);
      vscode.workspace.workspaceFolders =
        scenario === "added" || scenario === "stable" ? [first, owner] : [first];
      try {
        const previous = launches.length;
        const previousErrors = errors.length;
        await commands.get("postgresViz.load")();
        if (scenario === "added" || scenario === "stable") {
          const expected = scenario === "added" ? connection : otherConnection;
          assert.equal(launches.length, previous + 1);
          assert.equal(launches.at(-1).options.env.DATABASE_URL, expected);
          assert.equal(secrets.get(stableKey), expected);
          assert.equal(secrets.has(oldKey), false);
          assert.equal(errors.length, previousErrors);
        } else {
          assert.equal(launches.length, previous);
          assert.equal(secrets.get(oldKey), scenario === "removed" ? connection : undefined);
          assert.equal(secrets.has(stableKey), false);
          assert.equal(errors.length, previousErrors + 1);
          assert.match(errors.at(-1), /saved profile.*credential/i);
        }
        assert.deepEqual(workspaceState.get(stateKey), { profiles: [profile], activeId: profile.id });
      } finally {
        vscode.workspace.workspaceFile = saved.workspace;
        vscode.workspace.workspaceFolders = saved.folders;
        if (saved.environment === undefined) delete process.env.DATABASE_URL;
        else process.env.DATABASE_URL = saved.environment;
        activate(extensionContext);
      }
    },
  );
}

await test("empty environment connection opens the connection prompt", async () => {
  workspaceState.clear();
  secrets.clear();
  const before = process.env.DATABASE_URL;
  process.env.DATABASE_URL = "";
  inputValues = [undefined];
  try {
    await commands.get("postgresViz.load")();
    assert.equal(inputValues.length, 0);
  } finally {
    if (before === undefined) delete process.env.DATABASE_URL;
    else process.env.DATABASE_URL = before;
  }
});

await test("Capture asks which connection to use after saved workspace folders are reordered", async () => {
  const first = { name: "New first folder", uri: uri("/new-first") };
  const previous = { name: "Previous first folder", uri: workspaceFolder };
  const sibling = { name: "Sibling folder", uri: uri("/sibling") };
  const siblingKey = "postgresViz.connectionString:" + sibling.uri.toString();
  const savedWorkspaceFile = vscode.workspace.workspaceFile;
  const savedFolders = vscode.workspace.workspaceFolders;
  const savedQuickPick = vscode.window.showQuickPick;
  const savedEnvironment = process.env.DATABASE_URL;
  const stateKey = "postgresViz.connectionProfiles";
  workspaceState.clear();
  secrets.clear();
  secrets.set(key, connection);
  secrets.set(siblingKey, otherConnection);
  const environment = "postgresql://env-host/environment";
  process.env.DATABASE_URL = environment;
  vscode.workspace.workspaceFile = uri("/reordered.code-workspace");
  vscode.workspace.workspaceFolders = [first, previous, sibling];
  activate(extensionContext);
  try {
    let items;
    vscode.window.showQuickPick = async (options) => {
      items = options;
      return undefined;
    };
    const before = launches.length;
    await commands.get("postgresViz.load")();
    assert.equal(launches.length, before, "dismissal cancels capture");
    assert.equal(workspaceState.has(stateKey), false);
    assert.deepEqual(
      items.map((item) => item.label),
      [
        "Use connection from Previous first folder",
        "Use connection from Sibling folder",
        "Use DATABASE_URL",
        "Cancel",
      ],
    );
    assert.ok(!JSON.stringify(items).includes(connection));
    assert.ok(!JSON.stringify(items).includes(otherConnection));
    assert.ok(!JSON.stringify(items).includes(environment));

    vscode.window.showQuickPick = savedQuickPick;
    quickPickLabels = ["Use DATABASE_URL"];
    await commands.get("postgresViz.load")();
    assert.equal(launches.at(-1).options.env.DATABASE_URL, environment);
    assert.equal(workspaceState.has(stateKey), false);

    quickPickLabels = ["Use connection from Previous first folder"];
    await commands.get("postgresViz.load")();
    assert.equal(launches.at(-1).options.env.DATABASE_URL, connection);
    assert.equal(workspaceState.get(stateKey).profiles.length, 1);
    assert.equal(secrets.get(key), connection);
    assert.equal(secrets.get(siblingKey), otherConnection);

    vscode.window.showQuickPick = async () => assert.fail("existing profile resolves the choice");
    await commands.get("postgresViz.load")();
    assert.equal(launches.at(-1).options.env.DATABASE_URL, connection);
    workspaceState.set(stateKey, { profiles: [] });
    await commands.get("postgresViz.load")();
    assert.equal(launches.at(-1).options.env.DATABASE_URL, environment);
  } finally {
    vscode.window.showQuickPick = savedQuickPick;
    vscode.workspace.workspaceFile = savedWorkspaceFile;
    vscode.workspace.workspaceFolders = savedFolders;
    if (savedEnvironment === undefined) delete process.env.DATABASE_URL;
    else process.env.DATABASE_URL = savedEnvironment;
  }
});

await test("Capture recovers legacy connections from live saved workspace folders", async () => {
  const first = { name: "First", uri: workspaceFolder };
  const sibling = { name: "Sibling", uri: uri("/live-sibling") };
  const candidate = { name: "Candidate", uri: uri("/live-candidate") };
  const saved = {
    file: vscode.workspace.workspaceFile,
    folders: vscode.workspace.workspaceFolders,
    quickPick: vscode.window.showQuickPick,
    input: vscode.window.showInputBox,
    environment: process.env.DATABASE_URL,
  };
  const stateKey = "postgresViz.connectionProfiles";
  workspaceState.clear();
  secrets.clear();
  secrets.set("postgresViz.connectionString:" + candidate.uri.toString(), otherConnection);
  delete process.env.DATABASE_URL;
  vscode.workspace.workspaceFile = uri("/live.code-workspace");
  vscode.workspace.workspaceFolders = [first, sibling];
  activate(extensionContext);
  try {
    const before = launches.length;
    let prompts = 0;
    vscode.window.showInputBox = async () => {
      prompts++;
      return undefined;
    };
    const observed = [];
    vscode.window.showQuickPick = async (items) => {
      observed.push(items.map((item) => item.label));
      vscode.workspace.workspaceFolders = [first, sibling];
      return items[0];
    };
    vscode.workspace.workspaceFolders = [first, sibling, candidate];
    await commands.get("postgresViz.load")();
    assert.deepEqual(observed, [["Use connection from Candidate", "Cancel"]]);
    assert.equal(prompts, 0);
    assert.equal(workspaceState.has(stateKey), false);
    assert.equal(launches.length, before);

    await commands.get("postgresViz.load")();
    assert.equal(observed.length, 1, "removed folder must stay out of subsequent picks");
    assert.equal(prompts, 1);
    workspaceState.set(stateKey, { profiles: [] });
    vscode.workspace.workspaceFolders = [first, sibling, candidate];
    await commands.get("postgresViz.load")();
    assert.equal(observed.length, 1, "saved empty profiles suppress recovery");
    assert.equal(prompts, 2);
  } finally {
    vscode.workspace.workspaceFile = saved.file;
    vscode.workspace.workspaceFolders = saved.folders;
    vscode.window.showQuickPick = saved.quickPick;
    vscode.window.showInputBox = saved.input;
    if (saved.environment === undefined) delete process.env.DATABASE_URL;
    else process.env.DATABASE_URL = saved.environment;
  }
});

await test("A saved workspace leaves the first folder's legacy connection in its own scope", async () => {
  const first = { name: "First folder", uri: workspaceFolder };
  const sibling = { name: "Sibling folder", uri: uri("/sibling") };
  const workspaceFile = uri("/legacy.code-workspace");
  const savedWorkspaceFile = vscode.workspace.workspaceFile;
  const savedFolders = vscode.workspace.workspaceFolders;
  const savedSaveDialog = vscode.window.showSaveDialog;
  const stateKey = "postgresViz.connectionProfiles";
  try {
    vscode.window.showSaveDialog = async () => undefined;
    for (const folders of [[first, sibling], [sibling, first], [first]]) {
      const state = new Map([[stateKey, { profiles: [] }]]);
      const stored = new Map([[key, connection]]);
      const context = {
        ...extensionContext,
        workspaceState: {
          get: (id) => state.get(id),
          update: async (id, value) => state.set(id, value),
        },
        secrets: {
          get: async (id) => stored.get(id),
          store: async (id, value) => stored.set(id, value),
          delete: async (id) => stored.delete(id),
        },
      };
      vscode.workspace.workspaceFile = workspaceFile;
      vscode.workspace.workspaceFolders = folders;
      activate(context);
      await commands.get("postgresViz.connectionMenu")();
      assert.equal(
        stored.get(key),
        connection,
        "opening Manage Connections keeps the folder secret",
      );
      assert.deepEqual(state.get(stateKey).profiles, []);

      state.clear();
      await commands.get("postgresViz.connectionMenu")();
      assert.equal(state.has(stateKey), false, "Manage Connections leaves the profile state unset");
      quickPickLabels = ["Use connection from First folder"];
      await commands.get("postgresViz.load")();
      assert.equal(quickPickLabels.length, 0, "capture offers the first folder for explicit copy");
      const [copied] = state.get(stateKey).profiles;
      assert.equal(
        stored.get(`postgresViz.connectionProfile:${workspaceFile.toString()}:${copied.id}`),
        connection,
      );
      assert.equal(stored.get(key), connection, "copying leaves the folder secret available");

      state.clear();
      vscode.workspace.workspaceFile = undefined;
      vscode.workspace.workspaceFolders = [first];
      activate(context);
      await commands.get("postgresViz.connectionMenu")();
      const standaloneProfiles = state.get(stateKey).profiles;
      assert.equal(standaloneProfiles.length, 1, "the standalone folder migrates its own secret");
      assert.equal(
        stored.get(`postgresViz.connectionProfile:${workspaceFolder.toString()}:${standaloneProfiles[0].id}`),
        connection,
      );
      assert.equal(stored.has(key), false);
    }
  } finally {
    vscode.workspace.workspaceFile = savedWorkspaceFile;
    vscode.workspace.workspaceFolders = savedFolders;
    vscode.window.showSaveDialog = savedSaveDialog;
    activate(extensionContext);
  }
});

await test("Add connection accepts socket userinfo and IPv6 zone IDs", () => {
  for (const url of ["postgresql://alice@/ledger", "postgresql://[fe80::1%25en0]/ledger"]) {
    assert.equal(validateConnection(url), undefined, url);
  }
});

const { defaultProfileName } = await loadEditorModule("editors/vscode/connection-profiles.ts", {});
await test("Add connection accepts explicit ports on socket URLs", () => {
  for (const authority of [":5433", "alice@:5433"]) {
    const url = "postgresql://" + authority + "/ledger";
    assert.equal(validateConnection(url), undefined);
    assert.equal(defaultProfileName(url), "ledger@localhost");
  }
  for (const port of ["bad", "65536"]) {
    assert.match(validateConnection("postgresql://:" + port + "/ledger"), /connection URL/);
  }
});
await test("Add connection validates the effective pgx host and port lists", () => {
  for (const url of [
    "postgresql://db:0/ledger",
    "postgresql://db:65536/ledger",
    "postgresql://db/ledger?port=65536",
    "postgresql://db/ledger?port=5432&port=0",
    "postgresql://db/ledger?port=+5432",
    "postgresql://db/ledger?port=%205432",
    "postgresql://db/ledger?port=5432,5433",
    "postgresql://a:5432,b:5433/ledger?host=solo",
    "postgresql://alice:my password@db/ledger",
  ]) {
    assert.match(validateConnection(url) ?? "", /connection URL/, url);
  }
  for (const url of [
    "postgresql://db:1/ledger",
    "postgresql://db:65535/ledger",
    "postgresql://db:0/ledger?port=5432",
    "postgresql://db:65536/ledger?port=",
    "postgresql://db/ledger?port=0&port=5432",
    "postgresql://a:5432,b/ledger",
    "postgresql://a,b/ledger?port=5432",
    "postgresql://a:5432,b:5433/ledger?host=solo&port=5432",
    "postgresql://db/ledger?host=a%2Cb&port=5432%2C",
    "postgresql://[::1]:%35%34%33%32/ledger",
    "postgresql://alice:my%20password@db/ledger",
  ]) {
    assert.equal(validateConnection(url), undefined, url);
  }
});
await test("Add connection rejects malformed escapes in paths and userinfo", () => {
  for (const url of ["postgresql://db/bad%zz", "postgresql://alice:pw%@/reports"]) {
    assert.match(validateConnection(url) ?? "", /connection URL/);
  }
  assert.equal(validateConnection("postgresql://al%69ce:p%40ss@/le%64ger"), undefined);
  assert.equal(validateConnection("postgresql://db/%FF%2Fledger"), undefined);
});
await test("default profile name preserves database dot segments", () => {
  assert.equal(defaultProfileName("postgresql://localhost/a/../b"), "a/../b@localhost");
});

await test("Add connection suggests the database and hosts from effective URI settings", async () => {
  const showInputBox = vscode.window.showInputBox;
  try {
    for (const [url, expected] of [
      ["postgresql://dev/old?host=test&host=prod&dbname=stage&dbname=live", "live@prod"],
      ["postgresql://db/ledger?dbname=rate+cards", "rate+cards@db"],
      ["postgresql://db/old?database=alpha&dbname=beta&database=gamma", "gamma@db"],
      ["postgresql://db/old?database=alpha&dbn%61me=beta", "beta@db"],
      ["postgresql://db/old?database=alpha&DBNAME=beta", "alpha@db"],
      ["postgresql://db/%2Fledger", "/ledger@db"],
      ["postgresql://db/ledger#2026", "ledger#2026@db"],
      ["postgresql://db/ledger?dbname=ledger#2026", "ledger#2026@db"],
      ["postgresql://%2Fprivate%2Ftmp/ledger", "ledger@/private/tmp"],
      ["postgresql://db/ledger", "ledger@db"],
      ["postgresql://db/?dbname=rate%20cards", "rate cards@db"],
      ["postgresql://db/?dbname=caf%C3%A9", "café@db"],
    ]) {
      let suggested;
      vscode.window.showInputBox = async (options) => {
        if (options.validateInput) {
          assert.equal(options.validateInput(url), undefined, url);
          return url;
        }
        suggested = options.value;
      };
      quickPickLabels = ["Add connection"];
      await commands.get("postgresViz.connectionMenu")();
      assert.equal(suggested, expected, url);
    }
  } finally {
    vscode.window.showInputBox = showInputBox;
  }
});

await test("Add connection accepts encoded IPv6 and requires well-formed query pairs", () => {
  for (const url of [
    "postgresql://[fe80%3A%3A1]/ledger",
    "postgresql://[::1]:5432/ledger",
    "postgresql://[db.example.com]/ledger",
    "postgresql://[/private/tmp]/ledger",
    "postgresql://db/ledger?application_name=ledger%3Dnightly",
    "postgresql://db/ledger?",
    "postgresql://db/ledger?application_name=ledger&",
  ]) {
    assert.equal(validateConnection(url), undefined, url);
  }
  for (const url of [
    "postgresql://[]/ledger",
    "postgresql://[::1/ledger",
    "postgresql://[::1]extra/ledger",
    "postgresql://db/ledger?application_name",
    "postgresql://db/ledger?application_name=a=b",
    "postgresql://db/ledger?application_name=%zz",
    "postgresql://db/ledger?application_name=%00",
    "postgresql://db/ledger?application_name=ledger&&dbname=other",
  ]) {
    assert.match(validateConnection(url) ?? "", /connection URL/, url);
  }
});

const source = await loadEditorModule("editors/vscode/source.ts", { vscode });
const openEvidence = (capture, id) =>
  source.openEvidence(source.capturedEvidence(capture, id), () => true);
const query = "SELECT\n  id\nFROM item;";
const querySnapshot = {
  definitions: [{ ownerId: "inventory", sql: query }],
  evidence: [{ ...evidence, start: query.indexOf("id"), end: query.length }],
};
vscode.workspace.getConfiguration = () => ({ get: () => [] });
vscode.workspace.fs.readFile = async (target) => Buffer.from(files.get(target.path));
await test("Open SQL verifies complete captured declarations", async () => {
  const definition = "CREATE INDEX low_payment ON invoice (paid) WHERE paid < total";
  const capture = {
    ...snapshot,
    definitions: [{ ownerId: "inventory", sql: definition }],
  };
  const other = uri("/space folder/migrations/002/up.sql");
  const findFiles = vscode.workspace.findFiles;
  const candidates = [workspaceSource];
  try {
    vscode.workspace.findFiles = async (pattern) => (pattern.endsWith("up.sql") ? candidates : []);
    files.set(other.path, definition + ";");
    for (const decoy of [definition + "_due;", definition + " AND total > 10;", "x" + definition]) {
      files.set(workspaceSource.path, decoy);
      await openEvidence(capture, definitionEvidence.id);
      assert.equal(shown.at(-1).document.uri.path, "/untitled", decoy);
      candidates.push(other);
      await openEvidence(capture, definitionEvidence.id);
      assert.equal(shown.at(-1).document.uri, other, decoy);
      candidates.pop();
    }
    const prefix = "-- live\n";
    for (const suffix of ["", ";", " /* comment */ ;", " -- comment\n", "\n\\g\n"]) {
      files.set(workspaceSource.path, prefix + definition + suffix);
      await openEvidence(capture, definitionEvidence.id);
      assert.equal(shown.at(-1).document.uri, workspaceSource, suffix);
      assert.deepEqual(
        shown.at(-1).options.selection,
        new vscode.Range(prefix.length, prefix.length + definition.length),
      );
    }
    candidates.push(other);
    files.set(workspaceSource.path, definition + ";");
    await openEvidence(capture, definitionEvidence.id);
    assert.equal(shown.at(-1).document.uri.path, "/untitled");
  } finally {
    vscode.workspace.findFiles = findFiles;
  }
});

await test("Open SQL compares closed encoded files and dirty open text consistently", async () => {
  const other = uri("/space folder/migrations/002/up.sql");
  const prefix = "-- café 😀\r\n";
  const contents = prefix + sql;
  const { decode, findFiles, openTextDocument, textDocuments } = vscode.workspace;
  const { readFile } = vscode.workspace.fs;
  const candidates = [workspaceSource];
  const decoded = [];
  let bytes;
  try {
    vscode.workspace.findFiles = async (pattern) => (pattern.endsWith("up.sql") ? candidates : []);
    vscode.workspace.fs.readFile = async (target) =>
      target === workspaceSource ? bytes : readFile(target);
    vscode.workspace.decode = async (input, options) => {
      decoded.push(options.uri);
      const encoding = input[0] === 0xff ? "utf-16le" : input[0] === 0xfe ? "utf-16be" : "utf-8";
      return new TextDecoder(encoding).decode(input);
    };
    const document = {
      uri: workspaceSource,
      getText: () => contents,
      positionAt: (offset) => offset,
    };
    vscode.workspace.openTextDocument = async (input) =>
      input === workspaceSource ? document : openTextDocument(input);
    files.set(other.path, sql);
    for (bytes of [
      Buffer.from("\ufeff" + contents, "utf16le"),
      Buffer.from("\ufeff" + contents, "utf16le").swap16(),
      Buffer.from("\ufeff" + contents, "utf8"),
    ]) {
      await openEvidence(snapshot, evidence.id);
      assert.equal(shown.at(-1).document.uri, workspaceSource);
      assert.deepEqual(
        shown.at(-1).options.selection,
        new vscode.Range(prefix.length + evidence.start, prefix.length + evidence.end),
      );
      assert.equal(decoded.at(-1), workspaceSource);
      candidates.push(other);
      await openEvidence(snapshot, evidence.id);
      assert.equal(shown.at(-1).document.uri.path, "/untitled");
      candidates.pop();
    }

    bytes = Buffer.from("-- saved text without a declaration");
    vscode.workspace.textDocuments = [document];
    decoded.length = 0;
    await openEvidence(snapshot, evidence.id);
    assert.equal(shown.at(-1).document.uri, workspaceSource);
    assert.deepEqual(decoded, []);
    candidates.push(other);
    await openEvidence(snapshot, evidence.id);
    assert.equal(shown.at(-1).document.uri.path, "/untitled");
    assert.deepEqual(decoded, [other]);
  } finally {
    Object.assign(vscode.workspace, { decode, findFiles, openTextDocument, textDocuments });
    vscode.workspace.fs.readFile = readFile;
  }
});

await test("Open SQL finds only live SQL around psql commands and literal conditional arms", async () => {
  const archived = [
    String.raw`\echo ` + sql,
    String.raw`\echo 'message \\ ` + sql + "'",
    ["\\if false", "\\if true", sql, "\\endif", "\\endif"].join("\n"),
    ["\\if true", "SELECT 1;", "\\elif :unknown", sql, "\\else", sql, "\\endif"].join("\n"),
  ];
  for (const contents of archived) {
    files.set(workspaceSource.path, contents);
    await openEvidence(snapshot, evidence.id);
    assert.equal(shown.at(-1).document.uri.path, "/untitled", contents);
    files.set(workspaceSource.path, contents + "\n" + sql);
    await openEvidence(snapshot, evidence.id);
    assert.equal(shown.at(-1).document.uri, workspaceSource, contents);
    assert.equal(shown.at(-1).options.selection.start, contents.length + 1 + evidence.start);
  }
  for (const contents of [
    ["\\if false", sql, "\\elif TRUE", sql, "\\else", sql, "\\endif"].join("\n"),
    ["\\if false", sql, "\\else", sql, "\\endif"].join("\n"),
    String.raw`\echo 'message' \\ ` + sql,
    "SELECT 1 " + String.raw`\g \echo ` + sql + "\n" + sql,
    sql + String.raw` \echo ` + sql,
    "SELECT '\n\\if false\n'; /* \\if false */\n" + sql,
    "COPY archive FROM STDIN;\n\\if false\n\\.\n" + sql,
    "SELECT $$\n\\if false\n$$;\n" + sql,
  ]) {
    files.set(workspaceSource.path, contents);
    await openEvidence(snapshot, evidence.id);
    assert.equal(shown.at(-1).document.uri, workspaceSource, contents);
  }
});

await test("Open SQL skips psql COPY input and resumes at its terminator", async () => {
  const other = uri("/space folder/migrations/002/up.sql");
  const findFiles = vscode.workspace.findFiles;
  const candidates = [workspaceSource];
  try {
    vscode.workspace.findFiles = async (pattern) => (pattern.endsWith("up.sql") ? candidates : []);
    files.set(other.path, sql);
    for (const command of [
      "\\copy archive from stdin",
      '\\copy "archive schema"."from" ("column") FrOm STDIN WITH (FORMAT text)',
      "COPY archive FROM stdin\n\\g",
      'COPY archive ("column") FROM STDIN;',
      'COPY archive ("column") FROM /* input follows */ STDIN \\g',
    ]) {
      const copy = command + "\n" + sql + "\n\\.\n";
      files.set(workspaceSource.path, copy);
      await openEvidence(snapshot, evidence.id);
      assert.equal(shown.at(-1).document.uri.path, "/untitled", command);
      candidates.push(other);
      await openEvidence(snapshot, evidence.id);
      assert.equal(shown.at(-1).document.uri, other, command);
      candidates.pop();
      files.set(workspaceSource.path, copy + sql);
      await openEvidence(snapshot, evidence.id);
      assert.equal(shown.at(-1).document.uri, workspaceSource, command);
      assert.equal(shown.at(-1).options.selection.start, copy.length + evidence.start);
    }

    for (const command of [
      "\\copy archive FROM 'stdin'",
      "\\copy archive TO stdout",
      "\\copy (SELECT 'FROM STDIN') TO stdout",
      "\\copy archive FROM PROGRAM 'stdin'",
      "\\copy archive FROM pstdin",
      "\\if false\n\\copy archive FROM stdin\n\\endif",
      "COPY archive FROM stdin\n\\r\nSELECT 1 \\g",
      "COPY archive FROM 'stdin' \\g",
    ]) {
      files.set(workspaceSource.path, command + "\n" + sql);
      await openEvidence(snapshot, evidence.id);
      assert.equal(shown.at(-1).document.uri, workspaceSource, command);
    }
  } finally {
    vscode.workspace.findFiles = findFiles;
  }
});

await test("Open SQL excludes text after active quit and keeps possible paths uncertain", async () => {
  const other = uri("/space folder/migrations/002/up.sql");
  const findFiles = vscode.workspace.findFiles;
  const candidates = [workspaceSource];
  try {
    vscode.workspace.findFiles = async (pattern) => (pattern.endsWith("up.sql") ? candidates : []);
    files.set(other.path, sql);
    for (const command of ["\\q", "\\quit", "\\if true\n\\quit\n\\endif"]) {
      files.set(workspaceSource.path, command + "\n" + sql);
      await openEvidence(snapshot, evidence.id);
      assert.equal(shown.at(-1).document.uri.path, "/untitled", command);
      candidates.push(other);
      await openEvidence(snapshot, evidence.id);
      assert.equal(shown.at(-1).document.uri, other, command);
      candidates.pop();
    }

    for (const command of [
      "\\if false\n\\quit\n\\endif",
      "\\echo '\\quit'",
      "SELECT $$\\quit$$;",
    ]) {
      files.set(workspaceSource.path, command + "\n" + sql);
      await openEvidence(snapshot, evidence.id);
      assert.equal(shown.at(-1).document.uri, workspaceSource, command);
    }

    const possibleQuit = "\\if :flag\n\\if true\n\\quit\n\\endif\n";
    files.set(workspaceSource.path, possibleQuit + sql + "\n\\endif");
    candidates.push(other);
    await openEvidence(snapshot, evidence.id);
    assert.equal(shown.at(-1).document.uri, other);

    for (const contents of [
      possibleQuit + "\\endif\n" + sql,
      possibleQuit + "\\else\n" + sql + "\n\\endif",
    ]) {
      files.set(workspaceSource.path, contents);
      await openEvidence(snapshot, evidence.id);
      assert.equal(shown.at(-1).document.uri.path, "/untitled", contents);
    }
  } finally {
    vscode.workspace.findFiles = findFiles;
  }
});

await test("Open SQL detects overlapping matches before a comment and at EOF", async () => {
  const capture = { ...snapshot, definitions: [{ ownerId: "inventory", sql: "x + x" }] };
  for (const suffix of ["", " /* comment */"]) {
    files.set(workspaceSource.path, "SELECT x + x + x" + suffix);
    await openEvidence(capture, definitionEvidence.id);
    assert.equal(shown.at(-1).document.uri.path, "/untitled");
    files.set(workspaceSource.path, "SELECT x + x" + suffix);
    await openEvidence(capture, definitionEvidence.id);
    assert.equal(shown.at(-1).document.uri, workspaceSource);
  }
});

await test("Open SQL treats possible psql branches as uncertain source matches", async () => {
  for (const contents of [
    "\\if :flag\n" + sql,
    "\\if :flag\n" + sql + "\n\\endif",
    "\\if :flag\nSELECT 1;\n\\elif true\n" + sql + "\n\\endif",
    "\\if :flag\nSELECT 1;\n\\else\n" + sql + "\n\\endif",
    "\\if :flag\nCREATE FUNCTION f() RETURNS void LANGUAGE sql AS $$" + sql + "$$;\n\\endif",
  ]) {
    for (const live of ["", "\n" + sql]) {
      files.set(workspaceSource.path, contents + live);
      await openEvidence(snapshot, evidence.id);
      assert.equal(shown.at(-1).document.uri.path, "/untitled", contents + live);
    }
  }
  const prefix = "\\if :flag\n\\if false\n" + sql + "\n\\endif\n\\endif\n";
  files.set(workspaceSource.path, prefix + sql);
  await openEvidence(snapshot, evidence.id);
  assert.equal(shown.at(-1).document.uri, workspaceSource);
  assert.equal(shown.at(-1).options.selection.start, prefix.length + evidence.start);
});

await test("Open SQL matches applicable anonymous blocks and honors candidate ambiguity", async () => {
  for (const routine of [
    "DO $$BEGIN " + sql + " END$$;",
    "DO LANGUAGE plpgsql $$BEGIN " + sql + " END$$;",
    "DO 'BEGIN " + sql + " END' LANGUAGE \"plpgsql\";",
  ]) {
    files.set(workspaceSource.path, routine);
    await openEvidence(snapshot, evidence.id);
    assert.equal(shown.at(-1).document.uri, workspaceSource, routine);
    assert.equal(shown.at(-1).options.selection.start, routine.indexOf(sql) + evidence.start);
    files.set(workspaceSource.path, routine + "\n" + sql);
    await openEvidence(snapshot, evidence.id);
    assert.equal(shown.at(-1).document.uri.path, "/untitled", routine);
  }
  for (const archived of [
    "DO LANGUAGE plpython3u $$BEGIN " + sql + " END$$;",
    "DO $$BEGIN " + sql + " END$$ LANGUAGE sql;",
    "CREATE FUNCTION f() RETURNS void AS $$" + sql + "$$ LANGUAGE plpython3u;",
    "CREATE FUNCTION f() RETURNS void LANGUAGE c AS '" + sql + "', 'module';",
    "CREATE FUNCTION f() RETURNS text LANGUAGE sql SET opt TO '" + sql + "' AS 'SELECT 1';",
  ]) {
    files.set(workspaceSource.path, archived + "\n" + sql);
    await openEvidence(snapshot, evidence.id);
    assert.equal(shown.at(-1).document.uri, workspaceSource, archived);
    assert.equal(shown.at(-1).options.selection.start, archived.length + 1 + evidence.start);
  }
});

await test("Open SQL decodes Unicode-quoted routine bodies and maps physical selections", async () => {
  const definition = "SELECT 'café 😀';";
  const start = definition.indexOf("é");
  const capture = {
    definitions: [{ ownerId: "inventory", sql: definition }],
    evidence: [{ ...evidence, start, end: definition.length }],
  };
  for (const [prefix, statement, suffix] of [
    [
      "CREATE FUNCTION f() RETURNS void LANGUAGE sql AS U&'",
      String.raw`SELEC\0054 ''caf\00e9 \+01F600'';`,
      "';",
    ],
    [
      "CREATE PROCEDURE f() AS u&'",
      "SELEC!0054 ''caf!00e9 !D83D!DE00'';",
      "' /* escape */ UESCAPE '!' LANGUAGE plpgsql;",
    ],
    [
      "DO LANGUAGE plpgsql U&'",
      "SELEC!0054 ''caf!00e9 !+01F600'';",
      "' UESCAPE '!';",
    ],
  ]) {
    const contents = prefix + statement + suffix;
    files.set(workspaceSource.path, contents);
    await openEvidence(capture, evidence.id);
    assert.equal(shown.at(-1).document.uri, workspaceSource, contents);
    assert.deepEqual(
      shown.at(-1).options.selection,
      new vscode.Range(prefix.length + statement.indexOf("00e9") - 1, prefix.length + statement.length),
    );
    files.set(workspaceSource.path, contents + "\n" + definition);
    await openEvidence(capture, evidence.id);
    assert.equal(shown.at(-1).document.uri.path, "/untitled", contents);
  }
  for (const archived of [
    "COMMENT ON TABLE item IS U&'SELEC!0054 ''caf!00e9 !+01F600'';' UESCAPE '!';",
    "CREATE FUNCTION f() RETURNS void AS U&'SELECT ''café 😀'';' UESCAPE 'A' LANGUAGE sql;",
    "CREATE FUNCTION f() RETURNS void AS U&'SELECT ''café 😀'';', 'module' LANGUAGE sql;",
  ]) {
    files.set(workspaceSource.path, archived + "\n" + definition);
    await openEvidence(capture, evidence.id);
    assert.equal(shown.at(-1).document.uri, workspaceSource, archived);
    assert.equal(shown.at(-1).options.selection.start, archived.length + 1 + start);
  }

  const escaped = "SELEC!0054 ''!! !D83D!DE00'';";
  const prefix = "DO U&'";
  const decoded = "SELECT '! 😀';";
  files.set(workspaceSource.path, prefix + escaped + "' UESCAPE '!';");
  for (const [snippet, physical] of [["!", "!!"], ["😀", "!D83D!DE00"]]) {
    const start = decoded.indexOf(snippet);
    await openEvidence(
      {
        definitions: [{ ownerId: "inventory", sql: decoded }],
        evidence: [{ ...evidence, start, end: start + snippet.length }],
      },
      evidence.id,
    );
    assert.equal(shown.at(-1).document.uri, workspaceSource);
    const offset = prefix.length + escaped.indexOf(physical);
    assert.deepEqual(shown.at(-1).options.selection, new vscode.Range(offset, offset + physical.length));
  }
});

await test("Open SQL finds ordinary and continued routine strings at their physical offsets", async () => {
  const definition = "SELECT invoice_total() || ' USD';";
  const capture = {
    definitions: [{ ownerId: "inventory", sql: definition }],
    evidence: [{ ...evidence, start: definition.indexOf("'"), end: definition.length }],
  };
  const header = "CREATE FUNCTION total() RETURNS text LANGUAGE sql AS ";
  const ordinary = "SELECT invoice_total() || '' USD'';";
  const continued = "SELECT '\r\n  'invoice_total() || '' USD'';";
  const cases = [
    ["'" + ordinary + "'", ordinary],
    ["'" + continued + "'", continued],
    ["E'" + continued + "'", continued],
    ["$$" + definition + "$$", definition],
  ];
  for (const [literal, body] of cases) {
    const contents = "-- migration\r\n" + header + literal + ";";
    files.set(workspaceSource.path, contents);
    await openEvidence(capture, evidence.id);
    assert.equal(shown.at(-1).document.uri, workspaceSource, literal);
    assert.deepEqual(
      shown.at(-1).options.selection,
      new vscode.Range(contents.indexOf(body) + body.indexOf(" USD") - (body === definition ? 1 : 2),
        contents.indexOf(body) + body.length),
    );
    files.set(workspaceSource.path, contents + "\n" + definition);
    await openEvidence(capture, evidence.id);
    assert.equal(shown.at(-1).document.uri.path, "/untitled", literal);
  }
  for (const contents of [
    "SELECT '" + continued + "';",
    header + "'SELECT ' 'invoice_total() || '' USD'';';",
    header + "'SELECT ' /* gap */\n'invoice_total() || '' USD'';';",
    header + "'SELECT '\nE'invoice_total() || '' USD'';';",
    header + "'-- " + ordinary + "';",
    header.replace("LANGUAGE sql", "LANGUAGE c") + "'" + ordinary + "' /* /* gap */ */ , 'module';",
    "COMMENT ON FUNCTION total() IS '" + ordinary + "';",
  ]) {
    files.set(workspaceSource.path, contents);
    await openEvidence(capture, evidence.id);
    assert.equal(shown.at(-1).document.uri.path, "/untitled", contents);
  }

  const contents = header + "'" + continued + "';";
  files.set(workspaceSource.path, contents);
  for (const snippet of ["SELECT ", "invoice_total"]) {
    const start = definition.indexOf(snippet);
    await openEvidence(
      { ...capture, evidence: [{ ...evidence, start, end: start + snippet.length }] },
      evidence.id,
    );
    const physical = contents.indexOf(snippet);
    assert.deepEqual(shown.at(-1).options.selection, new vscode.Range(physical, physical + snippet.length));
  }
});

await test("Open SQL decodes E-string escapes in continued fragments before joining bytes", async () => {
  const header = "CREATE FUNCTION total() RETURNS text LANGUAGE sql AS E'";
  for (const [left, right, value] of [
    [String.raw`SELECT ''caf\303`, String.raw`\251'';`, "café"],
    [String.raw`SELECT ''\x4`, "1'';", "\x041"],
  ]) {
    const definition = "SELECT '" + value + "';";
    const contents = header + left + "'\n  '" + right + "';";
    const capture = {
      definitions: [{ ownerId: "inventory", sql: definition }],
      evidence: [definitionEvidence],
    };
    files.set(workspaceSource.path, contents);
    await openEvidence(capture, definitionEvidence.id);
    assert.equal(shown.at(-1).document.uri, workspaceSource, contents);
    assert.deepEqual(shown.at(-1).options.selection, new vscode.Range(header.length, contents.length - 2));
  }
});

await test("Open SQL searches decoded HCL SQL and maps quoted and indented ranges", async () => {
  const hcl = uri("/space folder/quoted.hcl");
  const findFiles = vscode.workspace.findFiles;
  const definition = 'SELECT\n  "item id"\nFROM item;';
  const capture = {
    definitions: [{ ownerId: "inventory", sql: definition }],
    evidence: [{ ...evidence, start: definition.indexOf('"'), end: definition.length }],
  };
  const quoted = String.raw`as = "SELECT\n  \"item id\"\nFROM item;"`;
  const indented = 'as = <<-SQL\r\n    SELECT\r\n      "item id"\r\n    FROM item;\r\n    SQL';
  const unindented = 'as = <<SQL\n' + definition + '\nSQL';
  vscode.workspace.findFiles = async (pattern) => (pattern.endsWith(".hcl") ? [hcl] : []);
  try {
    for (const contents of [quoted, indented, unindented]) {
      files.set(hcl.path, contents);
      await openEvidence(capture, evidence.id);
      assert.equal(shown.at(-1).document.uri, hcl, contents);
      assert.deepEqual(
        shown.at(-1).options.selection,
        new vscode.Range(contents.indexOf(contents === quoted ? '\\"item id' : '"item id'),
          contents.indexOf("FROM item;") + "FROM item;".length),
      );
      files.set(hcl.path, contents + "\n" + unindented);
      await openEvidence(capture, evidence.id);
      assert.equal(shown.at(-1).document.uri.path, "/untitled", "two SQL values are ambiguous");
    }
    for (const contents of [
      quoted.replace("as =", "comment ="),
      indented.replace("<<-SQL", "<<SQL").replace("    SQL", "SQL"),
      quoted.replace("SELECT", "-- SELECT"),
    ]) {
      files.set(hcl.path, contents);
      await openEvidence(capture, evidence.id);
      assert.equal(shown.at(-1).document.uri.path, "/untitled", contents);
    }
  } finally {
    vscode.workspace.findFiles = findFiles;
  }
});
await test("Open SQL excludes metadata and literals while matching quoted routine bodies", async () => {
  for (const quote of ["'", "$tag$"]) {
    const metadata = `COMMENT ON TABLE item IS ${quote}${sql}${quote};\n`;
    for (const archived of [metadata, `SELECT ${quote}${sql}${quote};`]) {
      files.set(workspaceSource.path, archived);
      await openEvidence(snapshot, evidence.id);
      assert.equal(shown.at(-1).document.uri.path, "/untitled");
    }
    const literal = quote === "'" ? "''--''" : "'--'";
    const routine = `CREATE OR REPLACE FUNCTION rebuild() RETURNS void LANGUAGE sql AS ${quote}SELECT ${literal}; ${sql}${quote};`;
    files.set(workspaceSource.path, metadata + routine);
    await openEvidence(snapshot, evidence.id);
    assert.equal(shown.at(-1).document.uri, workspaceSource);
    assert.equal(
      shown.at(-1).options.selection.start,
      metadata.length + routine.indexOf(sql) + evidence.start,
    );
  }
  const archived = uri("/space folder/archived/up.sql");
  const findFiles = vscode.workspace.findFiles;
  vscode.workspace.findFiles = async (pattern) =>
    pattern.endsWith("up.sql") ? [archived, workspaceSource] : [];
  try {
    files.set(archived.path, "COMMENT ON TABLE item IS $$" + sql + "$$;");
    files.set(workspaceSource.path, sql);
    await openEvidence(snapshot, evidence.id);
    assert.equal(shown.at(-1).document.uri, workspaceSource);
  } finally {
    vscode.workspace.findFiles = findFiles;
  }
});
await test("Open SQL excludes HCL comments while retaining quoted and heredoc SQL", async () => {
  const hcl = uri("/space folder/schema.hcl");
  const findFiles = vscode.workspace.findFiles;
  vscode.workspace.findFiles = async (pattern) => (pattern.endsWith(".hcl") ? [hcl] : []);
  try {
    for (const comment of ["# " + sql, "// " + sql, "/* " + sql + " */"]) {
      files.set(hcl.path, comment);
      await openEvidence(snapshot, evidence.id);
      assert.equal(shown.at(-1).document.uri.path, "/untitled");
      for (const field of [
        'as = "# ' + sql + '"',
        "as = <<-SQL\n-- # retired\n" + sql + "\n  SQL",
      ]) {
        files.set(hcl.path, comment + "\n" + field);
        await openEvidence(snapshot, evidence.id);
        assert.equal(shown.at(-1).document.uri, hcl);
        assert.equal(
          shown.at(-1).options.selection.start,
          comment.length + 1 + field.indexOf(sql) + evidence.start,
        );
      }
    }
    vscode.workspace.findFiles = async (pattern) =>
      pattern.endsWith(".hcl") ? [hcl] : [workspaceSource];
    files.set(hcl.path, "# " + sql);
    files.set(workspaceSource.path, sql);
    await openEvidence(snapshot, evidence.id);
    assert.equal(shown.at(-1).document.uri, workspaceSource);
  } finally {
    vscode.workspace.findFiles = findFiles;
  }
});
await test("Open SQL ignores archived definitions in identifiers, COPY data, and HCL values", async () => {
  const archived = uri("/space folder/archived/up.sql");
  const hcl = uri("/space folder/schema.hcl");
  const findFiles = vscode.workspace.findFiles;
  for (const [source, contents] of [
    [archived, 'CREATE TABLE "archived "" ' + sql + '" (id int);'],
    [archived, 'COPY archive ("definition") FROM /* data follows */ STDIN;\n' + sql + "\n\\.\n"],
    [archived, "COPY archive FROM STDIN; -- Retired: " + sql + "\nrow\n\\.\n"],
    [
      hcl,
      'view "inventory" {\n  as = <<-SQL\n    -- Retired: ' + sql + "\n    SELECT 1;\n  SQL\n}",
    ],
    [hcl, 'view "inventory" {\n  as = "SELECT 1; /* retired: ' + sql + ' */"\n}'],
    [hcl, 'table "archive" { comment = "Retired: ' + sql + '" }'],
    [hcl, 'table "archive" {\n  comment = <<-TEXT\n    ' + sql + "\n  TEXT\n}"],
  ]) {
    try {
      const candidates = [source];
      vscode.workspace.findFiles = async (pattern) =>
        candidates.filter((candidate) => candidate.path.endsWith(pattern.slice(3)));
      files.set(source.path, contents);
      await openEvidence(snapshot, evidence.id);
      assert.equal(shown.at(-1).document.uri.path, "/untitled", contents);
      candidates.push(workspaceSource);
      const live = "-- live\n" + sql;
      files.set(workspaceSource.path, live);
      await openEvidence(snapshot, evidence.id);
      assert.equal(shown.at(-1).document.uri, workspaceSource, contents);
      assert.deepEqual(
        shown.at(-1).options.selection,
        new vscode.Range(live.indexOf(sql) + evidence.start, live.indexOf(sql) + evidence.end),
        contents,
      );
    } finally {
      vscode.workspace.findFiles = findFiles;
    }
  }
});

await test("Open SQL resumes after COPY data and allows quoted names in live SQL", async () => {
  const definition = '"id" FROM item;';
  const copy = "COPY archive FROM stdin;\n\\\\.\n" + definition + "\n\\.\n";
  const live = "CREATE VIEW inventory AS SELECT " + definition;
  files.set(workspaceSource.path, copy + live);
  await openEvidence(
    { ...snapshot, definitions: [{ ownerId: "inventory", sql: definition }] },
    definitionEvidence.id,
  );
  assert.equal(shown.at(-1).document.uri, workspaceSource);
  assert.deepEqual(
    shown.at(-1).options.selection,
    new vscode.Range(copy.length + live.indexOf(definition), copy.length + live.length),
  );
});

await test("Open SQL maps multiline selections after a CR-terminated comment", async () => {
  const contents =
    "-- heading\r\n-- migration\rCREATE VIEW inventory AS " + query.replace("\n", "\r");
  files.set(workspaceSource.path, contents);
  await openEvidence(querySnapshot, evidence.id);
  assert.equal(shown.at(-1).document.uri, workspaceSource);
  assert.deepEqual(
    shown.at(-1).options.selection,
    new vscode.Range(contents.indexOf("id"), contents.length),
  );
});
await test("Open SQL skips comments and finds the executable routine body", async () => {
  const comments = [`/* outer /* nested */ ${sql} */\n`, `-- retired: ${sql}\n`];
  for (const comment of comments) {
    files.set(workspaceSource.path, comment);
    await openEvidence(snapshot, evidence.id);
    assert.equal(shown.at(-1).document.uri.path, "/untitled");
  }
  const retired = comments.join("");
  const routine = `CREATE FUNCTION migrate() RETURNS void AS $body$ -- retired: ${sql}\n${sql} $body$ LANGUAGE sql;`;
  files.set(workspaceSource.path, retired + routine);
  await openEvidence(snapshot, evidence.id);
  assert.equal(shown.at(-1).document.uri, workspaceSource);
  assert.equal(
    shown.at(-1).options.selection.start,
    retired.length + routine.lastIndexOf(sql) + evidence.start,
  );
});

await test("Open SQL accepts a routine body with a leading SQL comment", async () => {
  const body = "-- current migration\n" + sql;
  const routine = `CREATE FUNCTION migrate() RETURNS void AS $body$${body}$body$ LANGUAGE sql;`;
  files.set(workspaceSource.path, routine);
  await openEvidence(
    { ...snapshot, definitions: [{ ownerId: "inventory", sql: body }] },
    definitionEvidence.id,
  );
  assert.equal(shown.at(-1).document.uri, workspaceSource);
  assert.equal(shown.at(-1).options.selection.start, routine.indexOf(body));
});

await test("Open SQL maps a multiline LF selection to its CRLF migration", async () => {
  const contents = "-- migration\r\nCREATE VIEW inventory AS " + query.replaceAll("\n", "\r\n");
  files.set(workspaceSource.path, contents);
  await openEvidence(querySnapshot, evidence.id);
  assert.equal(shown.at(-1).document.uri, workspaceSource);
  assert.deepEqual(
    shown.at(-1).options.selection,
    new vscode.Range(contents.indexOf("id"), contents.length),
  );
});

await test("Open SQL matches decoded escape strings and selects their physical source", async () => {
  const start = query.indexOf("id");
  for (const [prefix, statement] of [
    ["-- query\n", query],
    [String.raw`-- query\n`, query],
    [String.raw`-- query\r`, String.raw`SELEC\u0054\n  \151d\x0aFROM item;`],
  ]) {
    const header = "-- migration\r\nCREATE FUNCTION migrate() RETURNS SETOF int LANGUAGE sql AS E'";
    const contents = header + prefix + statement + "';";
    files.set(workspaceSource.path, contents);
    await openEvidence(querySnapshot, evidence.id);
    assert.equal(shown.at(-1).document.uri, workspaceSource, contents);
    assert.deepEqual(
      shown.at(-1).options.selection,
      new vscode.Range(
        header.length + prefix.length + (statement === query ? start : statement.indexOf("\\151")),
        contents.length - 2,
      ),
    );
  }

  const unicode = "SELECT 'café 😀'";
  const statement = String.raw`SELECT ''caf\303\251 \U0001F600''`;
  const contents = "CREATE FUNCTION migrate() RETURNS text LANGUAGE sql AS E'" + statement + "';";
  files.set(workspaceSource.path, contents);
  await openEvidence(
    { ...snapshot, definitions: [{ ownerId: "inventory", sql: unicode }] },
    definitionEvidence.id,
  );
  assert.equal(shown.at(-1).document.uri, workspaceSource);
  assert.deepEqual(
    shown.at(-1).options.selection,
    new vscode.Range(contents.indexOf(statement), contents.length - 2),
  );

  files.set(workspaceSource.path, contents + "\n" + unicode + ";");
  await openEvidence(
    { ...snapshot, definitions: [{ ownerId: "inventory", sql: unicode }] },
    definitionEvidence.id,
  );
  assert.equal(shown.at(-1).document.uri.path, "/untitled");
});

await test("Open SQL rejects archived anchors in decoded comments and PostgreSQL dollar tags", async () => {
  const archived = uri("/space folder/archived/up.sql");
  const findFiles = vscode.workspace.findFiles;
  try {
    for (const contents of [
      `CREATE FUNCTION retired() RETURNS int LANGUAGE sql AS E'SELECT 1; -- archived: ${sql}';`,
      String.raw`CREATE FUNCTION retired() RETURNS int LANGUAGE sql AS E'SELECT 1; \x2d\x2d archived: ${sql}';`,
      `COMMENT ON TABLE item IS $tag$archived: ${sql}$tag$;`,
      `COMMENT ON TABLE item IS $x\u0301$archived: ${sql}$x\u0301$;`,
      `COMMENT ON TABLE item IS $\u0301x$archived: ${sql}$\u0301x$;`,
    ]) {
      files.set(archived.path, contents);
      vscode.workspace.findFiles = async (pattern) => (pattern.endsWith("up.sql") ? [archived] : []);
      await openEvidence(snapshot, evidence.id);
      assert.equal(shown.at(-1).document.uri.path, "/untitled", contents);
      vscode.workspace.findFiles = async (pattern) =>
        pattern.endsWith("up.sql") ? [archived, workspaceSource] : [];
      files.set(workspaceSource.path, "-- live\n" + sql);
      await openEvidence(snapshot, evidence.id);
      assert.equal(shown.at(-1).document.uri, workspaceSource, contents);
      assert.deepEqual(
        shown.at(-1).options.selection,
        new vscode.Range("-- live\n".length + evidence.start, "-- live\n".length + evidence.end),
      );
    }
    vscode.workspace.findFiles = findFiles;
    const metadata = "COMMENT ON TABLE item IS $x$archive$spare$x$;\n";
    files.set(workspaceSource.path, metadata + sql);
    await openEvidence(snapshot, evidence.id);
    assert.equal(shown.at(-1).document.uri, workspaceSource);
    assert.deepEqual(
      shown.at(-1).options.selection,
      new vscode.Range(metadata.length + evidence.start, metadata.length + evidence.end),
    );
  } finally {
    vscode.workspace.findFiles = findFiles;
  }
});
