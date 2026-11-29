import * as vscode from "vscode";
import { createHash, createHmac, randomBytes, randomUUID } from "node:crypto";
import { link, mkdtemp, readFile, realpath, rename, rmdir, unlink } from "node:fs/promises";
import { dirname, join } from "node:path";
import { captureSnapshot, type CaptureConfiguration } from "./capture";
import {
  ConnectionProfileStore,
  defaultProfileName,
  parseConnectionUrl,
  type ActiveConnection,
  type ConnectionProfile,
} from "./connection-profiles";
import type { Snapshot } from "../../viewer/snapshot";
import { PRISM_EDITOR, PrismEditor } from "./prism-editor";

interface CaptureOrigin {
  connectionId: string;
  settings: string;
  digest: string;
}

export function activate(context: vscode.ExtensionContext): void {
  const workspaceId = vscode.workspace.workspaceFolders?.[0]?.uri.toString() ?? "no-folder";
  const profiles = new ConnectionProfileStore(
    context.workspaceState,
    context.secrets,
    workspaceId,
    `postgresViz.connectionString:${workspaceId}`,
  );
  const connectionKey = randomBytes(32);
  const origins = new Map<string, CaptureOrigin>();
  let latest: Snapshot | undefined;
  let activeCapture: AbortController | undefined;
  const executable = context.asAbsolutePath(
    process.platform === "win32" ? "dist/postgres-viz.exe" : "dist/postgres-viz",
  );

  async function saveProfile(): Promise<ActiveConnection | undefined> {
    const input = await vscode.window.showInputBox({
      title: "postgres-viz: Add connection",
      prompt: "PostgreSQL connection URL",
      placeHolder: "postgresql://user:password@localhost:5432/database",
      password: true,
      ignoreFocusOut: true,
      validateInput: (value) =>
        parseConnectionUrl(value.trim())
          ? undefined
          : "Enter a postgres:// or postgresql:// connection URL.",
    });
    if (!input?.trim()) return;
    const connection = input.trim();
    const name = await vscode.window.showInputBox({
      title: "postgres-viz: Name connection",
      value: defaultProfileName(connection),
      ignoreFocusOut: true,
    });
    if (!name?.trim()) return;
    const profile = await profiles.save(name.trim(), connection);
    return { profile, conn: connection };
  }

  async function manageConnections(): Promise<void> {
    await profiles.migrateLegacy();
    const addOption = { label: "Add connection", profile: undefined };
    const activeId = profiles.activeProfile()?.id;
    const connections = profiles.list().map((profile) => ({
      label: profile.name,
      description: profile.id === activeId ? "Active" : undefined,
      profile,
    }));
    const selected = await vscode.window.showQuickPick<
      vscode.QuickPickItem & { profile?: ConnectionProfile }
    >([addOption, ...connections], { title: "postgres-viz: Connections" });
    if (!selected) return;
    if (!selected.profile) {
      await saveProfile();
      return;
    }
    const action = await vscode.window.showQuickPick(["Use connection", "Forget connection"], {
      title: selected.profile.name,
    });
    if (action === "Use connection") await profiles.setActive(selected.profile.id);
    if (action === "Forget connection") await profiles.delete(selected.profile.id);
  }

  async function capture(original?: vscode.Uri): Promise<void> {
    if (activeCapture) {
      void vscode.window.showInformationMessage(
        "postgres-viz: A database capture is already running.",
      );
      return;
    }
    const controller = new AbortController();
    activeCapture = controller;
    try {
      await profiles.migrateLegacy();
      const environmentConnection = process.env.DATABASE_URL;
      const connection =
        (await profiles.activeConnection()) ??
        (environmentConnection === undefined
          ? await saveProfile()
          : { conn: environmentConnection, profile: undefined });
      if (!connection?.conn) return;
      const connectionId = createHmac("sha256", connectionKey)
        .update(JSON.stringify([connection.profile?.id, connection.conn]))
        .digest("hex");
      const origin = original && origins.get(original.toString());
      const originalSettings = original && captureSettings(original);
      const inPlace =
        original &&
        origin &&
        origin.connectionId === connectionId &&
        origin.settings === JSON.stringify(originalSettings) &&
        (await matchesSnapshot(original, origin.digest)) &&
        (await supportsInPlaceRefresh(original));
      const output = inPlace ? original : await chooseOutput();
      if (!output) return;
      if (!inPlace && original && (await sameFile(original, output))) {
        throw new Error("Choose a different file to preserve the open snapshot.");
      }
      const settings = (inPlace && originalSettings) || captureSettings(output);
      const settingsKey = JSON.stringify(settings);
      const snapshot = await vscode.window.withProgress(
        {
          location: vscode.ProgressLocation.Notification,
          title: "postgres-viz: Capturing PostgreSQL",
          cancellable: true,
        },
        async (_progress, cancellation) => {
          const listener = cancellation.onCancellationRequested(() => controller.abort());
          if (cancellation.isCancellationRequested) controller.abort();
          try {
            const captured = await captureSnapshot(
              executable,
              connection.conn,
              settings,
              controller.signal,
            );
            const digest = await writeSnapshot(
              output,
              captured,
              controller.signal,
              inPlace ? origin.digest : undefined,
            );
            origins.set(output.toString(), {
              connectionId,
              settings: settingsKey,
              digest,
            });
            return captured;
          } finally {
            listener.dispose();
          }
        },
      );
      latest = snapshot;
      if (!inPlace) await vscode.commands.executeCommand("vscode.openWith", output, PRISM_EDITOR);
    } catch (error) {
      if (
        controller.signal.aborted &&
        (error === controller.signal.reason ||
          (error instanceof Error && error.name === "AbortError"))
      )
        return;
      throw error;
    } finally {
      activeCapture = undefined;
    }
  }

  async function exportSnapshot(): Promise<void> {
    const snapshot = latest;
    if (!snapshot) {
      void vscode.window.showInformationMessage("postgres-viz: Capture a database snapshot first.");
      return;
    }
    const output = await chooseOutput();
    if (output) await writeSnapshot(output, snapshot);
  }

  const register = (id: string, run: () => Promise<void>) =>
    vscode.commands.registerCommand(id, async () => {
      try {
        await run();
      } catch (error) {
        void vscode.window.showErrorMessage(`postgres-viz: ${String(error)}`);
      }
    });
  context.subscriptions.push(
    { dispose: () => activeCapture?.abort() },
    vscode.window.registerCustomEditorProvider(
      PRISM_EDITOR,
      new PrismEditor(vscode.Uri.joinPath(context.extensionUri, "dist", "viewer")),
      { webviewOptions: { retainContextWhenHidden: true } },
    ),
    register("postgresViz.load", () => capture()),
    register("postgresViz.refreshGraph", () => {
      const input = vscode.window.tabGroups.activeTabGroup.activeTab?.input;
      const destination =
        input instanceof vscode.TabInputCustom && input.viewType === PRISM_EDITOR
          ? input.uri
          : undefined;
      return capture(destination);
    }),
    register("postgresViz.exportGraphJson", exportSnapshot),
    register("postgresViz.connectionMenu", manageConnections),
  );
}

function captureSettings(uri: vscode.Uri): CaptureConfiguration {
  const config = vscode.workspace.getConfiguration("postgresViz", uri);
  return {
    schemas: config.get<string[]>("schemas") ?? [],
    excludeSchemas: config.get<string[]>("excludeSchemas") ?? [],
    includeFks: config.get<boolean>("includeForeignKeys") ?? true,
  };
}

async function sameFile(first: vscode.Uri, second: vscode.Uri): Promise<boolean> {
  if (first.toString() === second.toString()) return true;
  if (first.scheme !== "file" || second.scheme !== "file") return false;
  try {
    const [firstPath, secondPath] = await Promise.all([
      realpath(first.fsPath),
      realpath(second.fsPath),
    ]);
    return firstPath === secondPath;
  } catch {
    return false;
  }
}

function snapshotDigest(bytes: Uint8Array): string {
  return createHash("sha256").update(bytes).digest("hex");
}

async function matchesSnapshot(uri: vscode.Uri, digest: string): Promise<boolean> {
  try {
    return snapshotDigest(await vscode.workspace.fs.readFile(uri)) === digest;
  } catch {
    return false;
  }
}

async function chooseOutput(): Promise<vscode.Uri | undefined> {
  const workspace = vscode.workspace.workspaceFolders?.[0]?.uri;
  const defaultUri = workspace ? vscode.Uri.joinPath(workspace, "database.pgviz.json") : undefined;
  const output = await vscode.window.showSaveDialog({
    defaultUri,
    filters: { "postgres-viz Snapshot": ["json"] },
  });
  if (output && !output.path.endsWith(".pgviz.json")) {
    throw new Error("Choose a file name ending in .pgviz.json.");
  }
  return output;
}

async function supportsInPlaceRefresh(uri: vscode.Uri): Promise<boolean> {
  if (uri.scheme !== "file") return false;
  const probe = join(dirname(uri.fsPath), `.pgviz-${randomUUID()}.probe`);
  try {
    await link(uri.fsPath, probe);
  } catch {
    return false;
  }
  await unlink(probe);
  return true;
}

const changedDuringCapture =
  "The open snapshot changed during capture. Run refresh again to save a new snapshot.";

async function replaceCapture(
  temporary: string,
  destination: string,
  digest: string,
  signal?: AbortSignal,
): Promise<void> {
  // The private, same-filesystem directory gives rename an unused backup name.
  const directory = await mkdtemp(join(dirname(destination), ".pgviz-refresh-"));
  const backup = join(directory, "original.pgviz.json");
  try {
    await rename(destination, backup);
    try {
      if (snapshotDigest(await readFile(backup)) !== digest) throw new Error(changedDuringCapture);
      signal?.throwIfAborted();
      // link fails atomically if another writer has recreated destination.
      await link(temporary, destination);
    } catch (error) {
      try {
        await link(backup, destination);
      } catch {
        throw new Error(`Could not restore the open snapshot. Its previous file is at ${backup}.`, {
          cause: error,
        });
      }
      await unlink(backup);
      throw error;
    }
    await unlink(backup);
  } finally {
    // Never remove a retained backup (including after a failed restore).
    await rmdir(directory).catch(() => {});
  }
}

async function writeSnapshot(
  uri: vscode.Uri,
  snapshot: Snapshot,
  signal?: AbortSignal,
  expectedDigest?: string,
): Promise<string> {
  signal?.throwIfAborted();
  const temporary = vscode.Uri.joinPath(uri, "..", `.pgviz-${randomUUID()}.tmp`);
  const bytes = new TextEncoder().encode(JSON.stringify(snapshot) + "\n");
  const digest = snapshotDigest(bytes);
  try {
    await vscode.workspace.fs.writeFile(temporary, bytes);
    if (expectedDigest && !(await matchesSnapshot(uri, expectedDigest))) {
      throw new Error(changedDuringCapture);
    }
    signal?.throwIfAborted();
    if (expectedDigest) {
      await replaceCapture(temporary.fsPath, uri.fsPath, expectedDigest, signal);
      await vscode.workspace.fs.delete(temporary);
    } else {
      await vscode.workspace.fs.rename(temporary, uri, { overwrite: true });
    }
  } catch (error) {
    await vscode.workspace.fs.delete(temporary).then(undefined, () => undefined);
    throw error;
  }
  return digest;
}
