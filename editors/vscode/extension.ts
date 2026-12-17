import * as vscode from "vscode";
import { execFile } from "node:child_process";
import { createHash, createHmac, randomBytes, randomUUID } from "node:crypto";
import {
  constants,
  copyFile,
  link,
  lstat,
  mkdtemp,
  readlink,
  realpath,
  rename,
  rmdir,
  symlink,
  unlink,
} from "node:fs/promises";
import { dirname, join } from "node:path";
import { captureSnapshot, type CaptureConfiguration } from "./capture";
import {
  ConnectionProfileStore,
  defaultProfileName,
  legacyConnectionKey,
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
  const firstFolder = vscode.workspace.workspaceFolders?.[0]?.uri.toString() ?? "no-folder";
  const workspaceFile = vscode.workspace.workspaceFile;
  const workspaceId = workspaceFile?.toString() ?? firstFolder;
  const profiles = new ConnectionProfileStore(
    context.workspaceState,
    context.secrets,
    workspaceId,
    workspaceFile ? undefined : legacyConnectionKey(firstFolder),
    () =>
      (vscode.workspace.workspaceFolders ?? [])
        .map((folder) => folder.uri.toString())
        .filter((folder) => folder !== workspaceId),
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
    if (!input?.trim()) {
      return;
    }

    const connection = input.trim();
    const name = await vscode.window.showInputBox({
      title: "postgres-viz: Name connection",
      value: defaultProfileName(connection),
      ignoreFocusOut: true,
    });
    if (!name?.trim()) {
      return;
    }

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
    if (!selected) {
      return;
    }
    if (!selected.profile) {
      await saveProfile();
      return;
    }

    const action = await vscode.window.showQuickPick(["Use connection", "Forget connection"], {
      title: selected.profile.name,
    });
    if (action === "Use connection") {
      await profiles.setActive(selected.profile.id);
    }
    if (action === "Forget connection") {
      await profiles.delete(selected.profile.id);
    }
  }

  async function captureConnection(): Promise<
    { conn: string; profile?: ConnectionProfile } | undefined
  > {
    await profiles.migrateLegacy();
    const profile = profiles.activeProfile();
    if (profile) {
      const conn = await profiles.connection(profile.id);
      if (!conn) {
        throw new Error(
          "The saved profile has no connection credentials. Use Manage Connections to select or add a connection.",
        );
      }
      return { conn, profile };
    }

    const environment = process.env.DATABASE_URL;
    const workspaceFolders = (vscode.workspace.workspaceFolders ?? []).map(({ name, uri }) => ({
      name,
      path: uri.path,
      id: uri.toString(),
    }));
    const legacy = workspaceFile
      ? await profiles.legacyFolders(workspaceFolders.map((folder) => folder.id))
      : [];
    if (!legacy.length) {
      return environment ? { conn: environment } : saveProfile();
    }

    const options: (vscode.QuickPickItem & { folderId?: string; environment?: boolean })[] = [];
    for (const folder of workspaceFolders) {
      if (legacy.includes(folder.id)) {
        options.push({
          label: `Use connection from ${folder.name}`,
          description: folder.path,
          folderId: folder.id,
        });
      }
    }
    if (environment) {
      options.push({ label: "Use DATABASE_URL", environment: true });
    }
    options.push({ label: "Cancel" });

    const selected = await vscode.window.showQuickPick(options, {
      title: "postgres-viz: Choose a database connection",
    });
    if (
      selected?.folderId &&
      vscode.workspace.workspaceFolders?.some(
        (folder) => folder.uri.toString() === selected.folderId,
      )
    ) {
      return profiles.copyLegacyConnection(selected.folderId);
    }
    if (selected?.environment && environment) {
      return { conn: environment };
    }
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
      const connection = await captureConnection();
      if (!connection?.conn) {
        return;
      }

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

      const selected = inPlace ? { uri: original, digest: origin.digest } : await chooseOutput();
      if (!selected) {
        return;
      }
      const output = selected.uri;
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
          if (cancellation.isCancellationRequested) {
            controller.abort();
          }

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
              selected.digest,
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
      if (!inPlace) {
        await vscode.commands.executeCommand("vscode.openWith", output, PRISM_EDITOR);
      }
    } catch (error) {
      if (
        controller.signal.aborted &&
        (error === controller.signal.reason ||
          (error instanceof Error && error.name === "AbortError"))
      ) {
        return;
      }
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
    if (output) {
      await writeSnapshot(output.uri, snapshot, undefined, output.digest);
    }
  }

  async function columnImpact(): Promise<void> {
    const editor = vscode.window.activeTextEditor;
    const column = (
      await vscode.window.showInputBox({
        title: "postgres-viz: Check Column Impact",
        prompt: "Enter a SQL-qualified schema.table.column name",
        value: editor?.document.getText(editor.selection).trim(),
        validateInput: (value) => (value.trim() ? undefined : "Enter a column name."),
      })
    )?.trim();
    if (!column) {
      return;
    }

    const [snapshot] =
      (await vscode.window.showOpenDialog({
        title: "Choose a local postgres-viz snapshot",
        canSelectMany: false,
        filters: { JSON: ["json"] },
      })) ?? [];
    if (!snapshot) {
      return;
    }
    if (snapshot.scheme !== "file" || !snapshot.fsPath.endsWith(".pgviz.json")) {
      throw new Error("Choose a local .pgviz.json snapshot.");
    }

    const output = await vscode.window.withProgress(
      {
        location: vscode.ProgressLocation.Notification,
        title: "postgres-viz: Checking column impact",
        cancellable: true,
      },
      async (_progress, cancellation) => {
        if (cancellation.isCancellationRequested) {
          return;
        }
        const controller = new AbortController();
        const listener = cancellation.onCancellationRequested(() => controller.abort());
        try {
          return await new Promise<string | undefined>((resolve, reject) => {
            execFile(
              executable,
              ["impact", "--file", snapshot.fsPath, `--column=${column}`],
              {
                encoding: "utf8",
                env: { ...process.env, DATABASE_URL: undefined, PGPASSWORD: undefined },
                maxBuffer: 16 * 1024 * 1024,
                signal: controller.signal,
                windowsHide: true,
              },
              (error, stdout, stderr) => {
                if (controller.signal.aborted) {
                  resolve(undefined);
                } else if (!error) {
                  resolve(stdout);
                } else if (error.code === "ERR_CHILD_PROCESS_STDIO_MAXBUFFER") {
                  reject(
                    new Error(
                      "The impact report is too large to open in VS Code. Use the CLI with --depth N.",
                    ),
                  );
                } else if (typeof error.code === "string") {
                  reject(
                    new Error(
                      "Could not start the packaged CLI. Reinstall postgres-viz for this platform.",
                    ),
                  );
                } else {
                  reject(
                    new Error(
                      stderr.trim().replace(/^postgres-viz: /, "") || "Column impact failed.",
                    ),
                  );
                }
              },
            );
          });
        } finally {
          listener.dispose();
        }
      },
    );

    if (output === undefined) {
      return;
    }
    const document = await vscode.workspace.openTextDocument({
      content: output,
      language: "plaintext",
    });
    await vscode.window.showTextDocument(document);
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
    register("postgresViz.columnImpact", columnImpact),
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
  if (first.toString() === second.toString()) {
    return true;
  }
  if (first.scheme !== "file" || second.scheme !== "file") {
    return false;
  }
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

async function chooseOutput(): Promise<{ uri: vscode.Uri; digest?: string } | undefined> {
  const workspace = vscode.workspace.workspaceFolders?.[0]?.uri;
  const defaultUri = workspace ? vscode.Uri.joinPath(workspace, "database.pgviz.json") : undefined;
  const output = await vscode.window.showSaveDialog({
    defaultUri,
    filters: { "postgres-viz Snapshot": ["json"] },
  });
  if (output && !output.path.endsWith(".pgviz.json")) {
    throw new Error("Choose a file name ending in .pgviz.json.");
  }
  if (!output) {
    return;
  }
  await rejectSymlinkOutput(output);
  try {
    const bytes = await vscode.workspace.fs.readFile(output);
    return { uri: output, digest: snapshotDigest(bytes) };
  } catch (error) {
    if ((error as vscode.FileSystemError).code !== "FileNotFound") {
      throw error;
    }
    return { uri: output };
  }
}

const symlinkDestination = "The snapshot destination is a symbolic link. Choose a different file.";

async function isSymlinkOutput(uri: vscode.Uri): Promise<boolean> {
  if (uri.scheme !== "file") {
    return false;
  }
  const stat = await lstat(uri.fsPath).catch((error: NodeJS.ErrnoException) => {
    if (error.code !== "ENOENT") {
      throw error;
    }
  });
  return stat?.isSymbolicLink() ?? false;
}

async function rejectSymlinkOutput(uri: vscode.Uri): Promise<void> {
  if (await isSymlinkOutput(uri)) {
    throw new Error(symlinkDestination);
  }
}

async function supportsInPlaceRefresh(uri: vscode.Uri): Promise<boolean> {
  if (uri.scheme !== "file" || (await isSymlinkOutput(uri))) {
    return false;
  }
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

async function moveNew(from: vscode.Uri, to: vscode.Uri): Promise<void> {
  if (to.scheme !== "file") {
    await vscode.workspace.fs.rename(from, to, { overwrite: false });
    return;
  }
  try {
    await link(from.fsPath, to.fsPath);
  } catch (error) {
    // Some local filesystems do not support hard links.
    if (
      !["EPERM", "ENOTSUP", "ENOSYS", "EOPNOTSUPP"].includes(
        (error as NodeJS.ErrnoException).code ?? "",
      )
    ) {
      throw error;
    }
    await copyFile(from.fsPath, to.fsPath, constants.COPYFILE_EXCL);
  }
  await vscode.workspace.fs.delete(from);
}

async function replaceCapture(
  temporary: vscode.Uri,
  destination: vscode.Uri,
  digest: string,
  signal?: AbortSignal,
): Promise<void> {
  // The private, same-filesystem directory gives rename an unused backup name.
  const directory =
    destination.scheme === "file"
      ? await mkdtemp(join(dirname(destination.fsPath), ".pgviz-refresh-"))
      : undefined;
  const backup = directory
    ? vscode.Uri.file(join(directory, "original.pgviz.json"))
    : vscode.Uri.joinPath(destination, "..", `.pgviz-${randomUUID()}.backup`);

  try {
    if (directory) {
      await rejectSymlinkOutput(destination);
      await rename(destination.fsPath, backup.fsPath);
    } else {
      await vscode.workspace.fs.rename(destination, backup, { overwrite: false });
    }

    let displacedLink: string | undefined;
    try {
      if (directory && (await lstat(backup.fsPath)).isSymbolicLink()) {
        // The destination may have changed between lstat and rename.
        displacedLink = await readlink(backup.fsPath);
        throw new Error(symlinkDestination);
      }
      if (!(await matchesSnapshot(backup, digest))) {
        throw new Error(changedDuringCapture);
      }
      signal?.throwIfAborted();
      await moveNew(temporary, destination);
    } catch (error) {
      try {
        if (displacedLink !== undefined) {
          await symlink(displacedLink, destination.fsPath);
          await unlink(backup.fsPath);
        } else {
          await moveNew(backup, destination);
        }
      } catch {
        const path = directory ? backup.fsPath : backup.toString();
        throw new Error(`Could not restore the open snapshot. Its previous file is at ${path}.`, {
          cause: error,
        });
      }
      throw error;
    }

    await vscode.workspace.fs.delete(backup);
  } finally {
    // Never remove a retained backup (including after a failed restore).
    if (directory) {
      await rmdir(directory).catch(() => {});
    }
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
      await replaceCapture(temporary, uri, expectedDigest, signal);
    } else {
      await moveNew(temporary, uri);
    }
  } catch (error) {
    await vscode.workspace.fs.delete(temporary).then(undefined, () => undefined);
    throw error;
  }
  return digest;
}
