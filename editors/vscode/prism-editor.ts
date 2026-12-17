import * as vscode from "vscode";
import { lstatSync, readlinkSync, realpathSync } from "node:fs";
import { basename, dirname, isAbsolute, join, parse, resolve } from "node:path";
import { readSnapshot, type Snapshot } from "../../viewer/snapshot";
import { capturedEvidence, openEvidence } from "./source";

export const PRISM_EDITOR = "postgresViz.prism";

function canonicalPath(path: string): string | undefined {
  try {
    return realpathSync.native(path);
  } catch {
    return undefined;
  }
}

function snapshotWatchEntries(path: string): { entries: Set<string>; leaf?: string } {
  const entries = new Set<string>();
  const separator = process.platform === "win32" ? /[\\/]/ : "/";
  let directory = parse(path).root;
  let components = path.slice(directory.length).split(separator);
  let links = 0;

  while (components.length) {
    const component = components.shift();
    if (!component || component === ".") {
      continue;
    }
    if (component === "..") {
      directory = dirname(directory);
      continue;
    }

    const entry = join(directory, component);
    try {
      const stat = lstatSync(entry, { throwIfNoEntry: false });
      if (stat?.isSymbolicLink()) {
        entries.add(entry);
        if (++links > 64) {
          break;
        }
        let link = readlinkSync(entry);
        if (isAbsolute(link)) {
          const root = parse(link).root;
          directory = resolve(directory, root);
          link = link.slice(root.length);
        }
        // Resolve link targets before their remaining path components, including "..".
        components = link.split(separator).concat(components);
        continue;
      }

      const resolved = stat && canonicalPath(entry);
      if (!resolved || (components.length && !stat.isDirectory())) {
        // The first missing entry can make a dangling link resolvable when created.
        if (!components.length || entries.size) {
          entries.add(entry);
        }
        break;
      }
      if (!components.length) {
        entries.add(resolved);
        return { entries, leaf: resolved };
      }
      directory = resolved;
    } catch {
      break;
    }
  }

  return { entries };
}

export class PrismEditor implements vscode.CustomReadonlyEditorProvider {
  constructor(private readonly assets: vscode.Uri) {}

  openCustomDocument(uri: vscode.Uri): vscode.CustomDocument {
    return { uri, dispose() {} };
  }

  async resolveCustomEditor(
    { uri }: vscode.CustomDocument,
    panel: vscode.WebviewPanel,
  ): Promise<void> {
    const webview = panel.webview;
    webview.options = { enableScripts: true, localResourceRoots: [this.assets] };
    const parent = vscode.Uri.joinPath(uri, "..");

    let ready = false;
    let disposed = false;
    let revision = 0;
    let navigation = 0;
    let current: { snapshot: Snapshot; revision: number } | undefined;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let lastPath: string | undefined;
    let entries = new Set<string>();
    const watches = new Map<string, () => void>();

    const refresh = async (): Promise<void> => {
      const requestedRevision = ++revision;
      if (uri.scheme === "file") {
        watchCurrentTarget();
      }

      let next: Snapshot;
      try {
        const text = new TextDecoder().decode(await vscode.workspace.fs.readFile(uri));
        next = readSnapshot(JSON.parse(text));
      } catch (error) {
        if (!disposed && requestedRevision === revision) {
          current = undefined;
          await webview.postMessage({ type: "error", message: String(error) });
        }
        return;
      }

      if (disposed || requestedRevision !== revision) {
        return;
      }
      current = { snapshot: next, revision: requestedRevision };
      await webview.postMessage({ type: "snapshot", ...current, preserveSelection: true });
    };

    const scheduleRefresh = (changed: vscode.Uri, deleted = false): void => {
      if (!ready || disposed) {
        return;
      }
      if (changed.toString() !== uri.toString()) {
        if (uri.scheme !== "file" || changed.scheme !== "file") {
          return;
        }
        const directory = canonicalPath(dirname(changed.fsPath));
        const entry = directory && join(directory, basename(changed.fsPath));
        if (!entry || !entries.has(entry)) {
          const path = canonicalPath(uri.fsPath);
          const changedPath = canonicalPath(changed.fsPath);
          if (!path || path !== changedPath) {
            // A delete event may arrive after both spellings have stopped resolving.
            if (!deleted || path || changedPath || !entry || entry !== lastPath) {
              return;
            }
          }
        }
      }
      revision++;
      clearTimeout(timer);
      timer = setTimeout(() => void refresh(), 100);
    };

    function watchDirectory(directory: vscode.Uri): () => void {
      const watcher = vscode.workspace.createFileSystemWatcher(
        new vscode.RelativePattern(directory, "*"),
      );
      const subscriptions = [
        watcher,
        watcher.onDidChange(scheduleRefresh),
        watcher.onDidCreate(scheduleRefresh),
        watcher.onDidDelete((changed) => scheduleRefresh(changed, true)),
      ];
      return () => {
        for (const item of subscriptions) {
          item.dispose();
        }
      };
    }

    function watchCurrentTarget(): void {
      const target = snapshotWatchEntries(uri.fsPath);
      entries = target.entries;
      if (target.leaf) {
        lastPath = target.leaf;
      }

      const directories = new Set(Array.from(entries, (entry) => dirname(entry)));
      if (!directories.size) {
        directories.add(parent.fsPath);
      }

      for (const [directory, dispose] of watches) {
        if (directories.has(directory)) {
          continue;
        }
        dispose();
        watches.delete(directory);
      }
      for (const directory of directories) {
        if (watches.has(directory)) {
          continue;
        }
        const base = directory === parent.fsPath ? parent : vscode.Uri.file(directory);
        watches.set(directory, watchDirectory(base));
      }
    }

    if (uri.scheme === "file") {
      watchCurrentTarget();
    } else {
      watches.set(parent.fsPath, watchDirectory(parent));
    }

    const messages = webview.onDidReceiveMessage(async (message: unknown) => {
      if (disposed || !message || typeof message !== "object") {
        return;
      }
      if ("type" in message && message.type === "ready") {
        ready = true;
        clearTimeout(timer);
        await refresh();
      } else if (
        "type" in message &&
        message.type === "openEvidence" &&
        "evidenceId" in message &&
        typeof message.evidenceId === "string" &&
        current &&
        "revision" in message &&
        message.revision === current.revision &&
        current.revision === revision
      ) {
        const evidence = capturedEvidence(current.snapshot, message.evidenceId);
        if (!evidence) {
          return;
        }

        const requestedNavigation = ++navigation;
        const requestedRevision = current.revision;
        const canShow = () =>
          !disposed && requestedNavigation === navigation && requestedRevision === revision;
        try {
          await openEvidence(evidence, canShow);
        } catch (error) {
          if (canShow()) {
            void vscode.window.showErrorMessage(`postgres-viz: ${String(error)}`);
          }
        }
      }
    });

    panel.onDidDispose(() => {
      disposed = true;
      clearTimeout(timer);
      for (const dispose of watches.values()) {
        dispose();
      }
      messages.dispose();
    });

    const asset = (name: string) =>
      String(webview.asWebviewUri(vscode.Uri.joinPath(this.assets, name)));
    try {
      const html = new TextDecoder().decode(
        await vscode.workspace.fs.readFile(vscode.Uri.joinPath(this.assets, "index.html")),
      );
      if (disposed) {
        return;
      }

      const csp = `default-src 'none'; script-src ${webview.cspSource}; style-src ${webview.cspSource} 'unsafe-inline';`;
      webview.html = html
        .replace("<head>", `<head><meta http-equiv="Content-Security-Policy" content="${csp}">`)
        .replace('"./main.js"', `"${asset("main.js")}"`)
        .replace('"./style.css"', `"${asset("style.css")}"`);
    } catch (error) {
      if (!disposed) {
        void vscode.window.showErrorMessage(
          `postgres-viz could not load the snapshot viewer: ${String(error)}`,
        );
      }
    }
  }
}
