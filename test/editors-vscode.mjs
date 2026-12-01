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
import { build } from "esbuild";

const uri = (path) => ({ path, toString: () => `file://${path}` });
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
  [file.path, JSON.stringify(snapshot)],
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
    createFileSystemWatcher(pattern) {
      watched = pattern;
      return watcher;
    },
    getConfiguration: () => ({ get: () => undefined }),
    fs: {
      async readFile({ path }) {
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
    async showTextDocument(document, options) {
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
  new Function("require", "module", "exports", result.outputFiles[0].text)(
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
assert.equal(watched.base.path, "/space folder");
assert.equal(watched.pattern, "*");
assert.match(panel.webview.html, /Content-Security-Policy/);
assert.match(panel.webview.html, /webview:\/extension\/dist\/viewer\/main\.js/);
assert.match(panel.webview.html, /webview:\/extension\/dist\/viewer\/style\.css/);
assert.deepEqual(sent, []);

await listeners.get("message")({ type: "ready" });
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
files.set(otherSource.path, sql);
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

files.set(file.path, JSON.stringify({ ...snapshot, version: 2 }));
listeners.get("change")(file);
await setTimeout(150);
assert.equal(sent[2].type, "error");
assert.match(sent[2].message, /unsupported version 2/);
listeners.get("change")(file);
listeners.get("dispose")();
assert.equal(cleaned, true);
assert.equal(listeners.has("change"), false);
await setTimeout(150);
assert.equal(sent.length, 3);

console.log(
  "VS Code provider loaded the viewer, refreshed snapshots, and opened verified evidence",
);

const launches = [];
let behavior;
const childProcess = {
  spawn(executable, args, options) {
    const child = new EventEmitter();
    launches.push({ executable, args, options, child });
    void behavior(child, args[2], options);
    return child;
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
assert.deepEqual(JSON.parse(await snapshotText(file)), snapshot);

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

output = exportFile;
await commands.get("postgresViz.exportGraphJson")();
assert.equal(renames.length, 0);
assert.deepEqual(JSON.parse(await snapshotText(exportFile)), snapshot);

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

const { openEvidence } = await loadEditorModule("editors/vscode/source.ts", { vscode });
const query = "SELECT\n  id\nFROM item;";
const querySnapshot = {
  definitions: [{ ownerId: "inventory", sql: query }],
  evidence: [{ ...evidence, start: query.indexOf("id"), end: query.length }],
};
vscode.workspace.getConfiguration = () => ({ get: () => [] });
vscode.workspace.fs.readFile = async (target) => Buffer.from(files.get(target.path));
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
