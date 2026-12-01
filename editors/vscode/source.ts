import * as vscode from "vscode";
import type { Snapshot } from "../../viewer/snapshot";

function uniqueOffset(text: string, definition: string): number {
  const offset = text.indexOf(definition);
  return offset >= 0 && text.lastIndexOf(definition) === offset ? offset : -1;
}

// The inner lexer needs the SQL the server sees. Map its ranges back to the
// migration spelling when the surrounding string has doubled/escaped quotes.
function* excludedBody(body: string, base: number, delimiter: string): Generator<[number, number]> {
  const escapes = delimiter.length === 2 ? /''|\\['\\]/g : /''/g;
  if (!delimiter.endsWith("'") || body.search(escapes) < 0) {
    yield* excludedSql(body, base);
    return;
  }
  const removed: number[] = [];
  const decoded = body.replace(escapes, (pair: string, offset: number) => {
    removed.push(offset - removed.length);
    return pair[1]!;
  });
  let count = 0;
  const original = (offset: number) => {
    while (count < removed.length && removed[count]! < offset) count++;
    return base + offset + count;
  };
  for (const [start, end] of excludedSql(decoded)) yield [original(start), original(end)];
}

function* excludedSql(text: string, base = 0): Generator<[number, number]> {
  const tokens = /--|\/\*|[Ee]'|'|"|\$(?:[\p{L}_][\p{L}\p{N}_]*)?\$|[\p{L}_][\p{L}\p{N}_$]*|\S/gu;
  let token;
  let previous = "";
  let routine = false;
  let depth = 0;
  while ((token = tokens.exec(text))) {
    const delimiter = token[0];
    const start = token.index;
    let end = tokens.lastIndex;
    if (delimiter === "--") {
      const newline = text.indexOf("\n", end);
      end = newline < 0 ? text.length : newline;
    } else if (delimiter === "/*") {
      const markers = /\/\*|\*\//g;
      markers.lastIndex = end;
      let nesting = 1;
      while (nesting > 0) {
        const marker = markers.exec(text);
        if (!marker) break;
        nesting += marker[0] === "/*" ? 1 : -1;
      }
      end = nesting ? text.length : markers.lastIndex;
    } else if (
      delimiter.endsWith("'") ||
      delimiter === '"' ||
      (delimiter.length > 1 && delimiter.startsWith("$"))
    ) {
      const bodyStart = end;
      let bodyEnd;
      const quote = delimiter.at(-1)!;
      if (quote === "$") {
        const close = text.indexOf(delimiter, end);
        bodyEnd = close < 0 ? text.length : close;
        end = close < 0 ? text.length : close + delimiter.length;
      } else {
        while (end < text.length) {
          const ch = text[end++];
          if (ch === quote) {
            if (text[end] !== quote) break;
            end++;
          } else if (ch === "\\" && delimiter.length === 2) end++;
        }
        bodyEnd = end - 1;
      }
      if (quote !== '"' && routine && depth === 0 && previous === "as") {
        yield* excludedBody(text.slice(bodyStart, bodyEnd), base + bodyStart, delimiter);
      } else if (quote !== '"') yield [base + start, base + end];
      previous = "";
      tokens.lastIndex = end;
      continue;
    } else {
      const word = delimiter.toLowerCase();
      if (
        (word === "function" || word === "procedure") &&
        (previous === "create" || previous === "replace")
      )
        routine = true;
      if (word === "(") depth++;
      if (word === ")") depth--;
      if (word === ";") routine = false;
      previous = word;
      continue;
    }
    yield [base + start, base + end];
    tokens.lastIndex = end;
  }
}

function firstSqlToken(text: string): number {
  const whitespace = /\s*/y;
  let offset = whitespace.exec(text)![0].length;
  if (text.startsWith("--", offset) || text.startsWith("/*", offset)) {
    for (const [start, end] of excludedSql(text)) {
      if (start !== offset || !(text.startsWith("--", start) || text.startsWith("/*", start)))
        break;
      whitespace.lastIndex = end;
      offset = end + whitespace.exec(text)![0].length;
    }
  }
  return offset;
}

function* hclComments(text: string): Generator<[number, number]> {
  const tokens = /#|\/\/|\/\*|"|<<(-?)([\p{L}_][\p{L}\p{N}_-]*)[^\S\n]*\n/gu;
  let token;
  while ((token = tokens.exec(text))) {
    let end = tokens.lastIndex;
    if (token[0] === '"') {
      while (end < text.length) {
        const ch = text[end++];
        if (ch === '"') break;
        if (ch === "\\") end++;
      }
    } else if (token[2]) {
      while (end < text.length) {
        const newline = text.indexOf("\n", end);
        const line = text.slice(end, newline < 0 ? text.length : newline);
        end = newline < 0 ? text.length : newline + 1;
        if ((token[1] ? line.trim() : line) === token[2]) break;
      }
    } else {
      const block = token[0] === "/*";
      const close = text.indexOf(block ? "*/" : "\n", end);
      end = close < 0 ? text.length : close + (block ? 2 : 0);
      yield [token.index, end];
    }
    tokens.lastIndex = end;
  }
}

function* sourceOffsets(
  text: string,
  definition: string,
  sql: boolean,
  anchor: number,
): Generator<number> {
  let offset = text.indexOf(definition);
  if (offset < 0) return;
  const comments = sql ? excludedSql(text) : hclComments(text);
  let comment = comments.next().value;
  while (offset >= 0) {
    while (comment && comment[1] <= offset + anchor) comment = comments.next().value;
    if (!comment || offset + anchor < comment[0]) yield offset;
    offset = text.indexOf(definition, offset + 1);
  }
}

function originalOffset(text: string, normalized: number): number {
  let offset = normalized;
  for (let cr = text.indexOf("\r\n"); cr >= 0 && cr < offset; cr = text.indexOf("\r\n", cr + 2)) {
    offset++;
  }
  return offset;
}

async function verifiedSource(
  definition: string,
): Promise<{ document: vscode.TextDocument; offsetAt: (index: number) => number } | undefined> {
  const normalized = definition.replace(/\r\n?/g, "\n");
  const anchor = firstSqlToken(normalized);
  const matches = (uri: vscode.Uri, text: string) =>
    sourceOffsets(text.replace(/\r\n?/g, "\n"), normalized, uri.path.endsWith(".sql"), anchor);
  const config = vscode.workspace.getConfiguration("postgresViz");
  const builtInExclusions = ["**/node_modules/**", "**/.git/**"];
  const files = (pattern: string, key: string) =>
    vscode.workspace.findFiles(
      pattern,
      `{${[...builtInExclusions, ...(config.get<string[]>(key) ?? [])].join(",")}}`,
    );
  let candidates: vscode.Uri[];
  try {
    const [sql, hcl] = await Promise.all([
      files("**/up.sql", "sqlMigrationExcludeGlobs"),
      files("**/*.hcl", "hclExcludeGlobs"),
    ]);
    candidates = [...sql, ...hcl];
  } catch {
    return undefined;
  }
  const decoder = new TextDecoder();
  let match: vscode.Uri | undefined;
  for (const uri of candidates) {
    try {
      const open = vscode.workspace.textDocuments.find(
        (doc) => doc.uri.toString() === uri.toString(),
      );
      const text = open?.getText() ?? decoder.decode(await vscode.workspace.fs.readFile(uri));
      for (const _offset of matches(uri, text)) {
        if (match) return undefined;
        match = uri;
      }
    } catch {
      // A migration may have moved while searching.
    }
  }
  if (!match) return undefined;
  try {
    const document = await vscode.workspace.openTextDocument(match);
    const text = document.getText();
    const offsets = matches(match, text);
    const first = offsets.next();
    if (first.done || !offsets.next().done) return undefined;
    return {
      document,
      offsetAt: (index) =>
        originalOffset(
          text,
          first.value + definition.slice(0, index).replaceAll("\r\n", "\n").length,
        ),
    };
  } catch {
    return undefined;
  }
}

export async function openEvidence(snapshot: Snapshot, evidenceId: string): Promise<void> {
  const evidence = snapshot.evidence.find((item) => item.id === evidenceId);
  if (!evidence) return;
  const sql = snapshot.definitions.find(
    (definition) => definition.ownerId === evidence.ownerId,
  )?.sql;
  if (sql === undefined) return;
  const source = sql ? await verifiedSource(sql) : undefined;
  const document =
    source?.document ??
    (await vscode.workspace.openTextDocument({
      language: "sql",
      content: sql,
    }));
  const snippet = evidence.snippet || sql;
  const start = evidence.start ?? uniqueOffset(sql, snippet);
  const end = evidence.end ?? start + snippet.length;
  const offsetAt = (index: number) => document.positionAt(source?.offsetAt(index) ?? index);
  const selection = start >= 0 ? new vscode.Range(offsetAt(start), offsetAt(end)) : undefined;
  await vscode.window.showTextDocument(document, {
    viewColumn: vscode.ViewColumn.Beside,
    preview: true,
    selection,
  });
}
