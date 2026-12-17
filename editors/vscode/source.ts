import * as vscode from "vscode";
import type { Evidence, Snapshot } from "../../viewer/snapshot";

function uniqueOffset(text: string, definition: string): number {
  const offset = text.indexOf(definition);
  return offset >= 0 && text.lastIndexOf(definition) === offset ? offset : -1;
}

type OffsetMap = (offset: number, end?: boolean) => number;
type MappedText = { text: string; offsetAt: OffsetMap };
type Replacement = [start: number, end: number, value: string];
type Activity = "live" | "inactive" | "uncertain";
type ExcludedRange = [start: number, end: number, body?: MappedText, nextActivity?: Activity];

const controlEscapes: Readonly<Record<string, string>> = {
  b: "\b",
  f: "\f",
  n: "\n",
  r: "\r",
  t: "\t",
};

// Store only the changed spans and map UTF-16 boundaries into the original spelling.
function replaceMapped(text: string, replacements: Iterable<Replacement>): MappedText {
  const spans: { start: number; end: number; originalStart: number; originalEnd: number }[] = [];
  let decoded = "";
  let previous = 0;
  for (const [originalStart, originalEnd, value] of replacements) {
    decoded += text.slice(previous, originalStart);
    const start = decoded.length;
    decoded += value;
    spans.push({ start, end: decoded.length, originalStart, originalEnd });
    previous = originalEnd;
  }
  return {
    text: decoded + text.slice(previous),

    offsetAt(offset, end) {
      let low = 0;
      let high = spans.length;
      while (low < high) {
        const mid = Math.floor((low + high) / 2);
        const boundary = spans[mid]!.end;
        if (boundary < offset || (boundary === offset && !end)) {
          low = mid + 1;
        } else {
          high = mid;
        }
      }
      const next = spans[low];
      if (next && offset >= next.start) {
        return end && offset > next.start ? next.originalEnd : next.originalStart;
      }
      const last = spans[low - 1];
      return last ? offset + last.originalEnd - last.end : offset;
    },
  };
}

function* sqlEscapes(body: string, boundaries: number[]) {
  const escapes =
    /''|\\([0-7]{1,3}|x[0-9a-fA-F]{1,2})|\\(?:u([0-9a-fA-F]{4})|U([0-9a-fA-F]{8})|(.))/gsu;
  let start = 0;
  for (const end of [...boundaries, body.length]) {
    for (const match of body.slice(start, end).matchAll(escapes)) {
      yield [start + match.index, match] as const;
    }
    start = end;
  }
}

function* decodedBytes(
  parts: [start: number, end: number, value: number][],
): Generator<Replacement> {
  const encoded = Uint8Array.from(parts, ([, , value]) => value);
  const decoded = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(encoded);
  let offset = 0;
  for (const character of decoded) {
    const [start] = parts[offset]!;
    offset += Buffer.byteLength(character);
    yield [start, parts[offset - 1]![1], character];
  }
}

function* escapeReplacements(body: string, boundaries: number[]): Generator<Replacement> {
  let bytes: [start: number, end: number, value: number][] = [];
  for (const [start, match] of sqlEscapes(body, boundaries)) {
    const [raw, digits, shortUnicode, longUnicode, escaped] = match;
    if (bytes.length && (!digits || bytes.at(-1)![1] !== start)) {
      yield* decodedBytes(bytes);
      bytes = [];
    }
    const end = start + raw.length;
    if (digits) {
      const byte = digits.startsWith("x")
        ? Number.parseInt(digits.slice(1), 16)
        : Number.parseInt(digits, 8);
      bytes.push([start, end, byte]);
      continue;
    }
    const unicode = shortUnicode ?? longUnicode;
    if (escaped === "u" || escaped === "U") {
      throw new Error("Invalid SQL Unicode escape");
    }
    const value = unicode
      ? String.fromCodePoint(Number.parseInt(unicode, 16))
      : (controlEscapes[escaped ?? ""] ?? escaped ?? "'");
    yield [start, end, value];
  }
  if (bytes.length) {
    yield* decodedBytes(bytes);
  }
}

function composeMapped(outer: MappedText, inner: MappedText): MappedText {
  return {
    text: inner.text,
    offsetAt: (offset, end) => outer.offsetAt(inner.offsetAt(offset, end), end),
  };
}

function normalizeLines(body: MappedText): MappedText {
  return composeMapped(
    body,
    replaceMapped(
      body.text,
      Array.from(body.text.matchAll(/\r\n?/g), ({ 0: newline, index }) => [
        index,
        index + newline.length,
        "\n",
      ]),
    ),
  );
}

function* unicodeReplacements(body: string, escape: string): Generator<Replacement> {
  const digits = /\+[0-9a-f]{6}|[0-9a-f]{4}/iy;
  const readPoint = () => {
    const match = digits.exec(body);
    if (!match) {
      throw new Error("Invalid SQL Unicode escape");
    }
    return Number.parseInt(match[0].replace(/^\+/, ""), 16);
  };
  for (
    let start = body.indexOf(escape);
    start >= 0;
    start = body.indexOf(escape, digits.lastIndex)
  ) {
    digits.lastIndex = start + 1;
    if (body[digits.lastIndex] === escape) {
      yield [start, ++digits.lastIndex, escape];
      continue;
    }
    let point = readPoint();
    if (point >= 0xd800 && point <= 0xdbff) {
      if (body[digits.lastIndex++] !== escape) {
        throw new Error("Invalid SQL Unicode surrogate");
      }
      const low = readPoint();
      if (low < 0xdc00 || low > 0xdfff) {
        throw new Error("Invalid SQL Unicode surrogate");
      }
      point = 0x10000 + ((point - 0xd800) << 10) + low - 0xdc00;
    }
    yield [start, digits.lastIndex, String.fromCodePoint(point)];
  }
}

function quotedSql(
  raw: MappedText,
  delimiter: string,
  gaps: Replacement[],
  unicodeEscape?: string,
): MappedText | undefined {
  try {
    const body = gaps.length ? composeMapped(raw, replaceMapped(raw.text, gaps)) : raw;
    let removed = 0;
    const boundaries = gaps.map(([start, end]) => {
      const boundary = start - removed;
      removed += end - start;
      return boundary;
    });

    const quote = delimiter.at(-1)!;
    const doubledQuotes = quote === '"' ? /""/g : /''/g;
    const replacements =
      delimiter.length === 2
        ? escapeReplacements(body.text, boundaries)
        : Array.from(body.text.matchAll(doubledQuotes), ({ index }): Replacement => [
            index,
            index + 2,
            quote,
          ]);

    let decoded = composeMapped(body, replaceMapped(body.text, replacements));
    if (unicodeEscape) {
      decoded = composeMapped(
        decoded,
        replaceMapped(decoded.text, unicodeReplacements(decoded.text, unicodeEscape)),
      );
    }

    if (decoded.text.includes("\0") || /[\uD800-\uDFFF]/u.test(decoded.text)) {
      return undefined;
    }
    return normalizeLines(decoded);
  } catch {
    return undefined;
  }
}

function sqlCommentEnd(text: string, start: number): number {
  if (text.startsWith("--", start)) {
    const newline = text.indexOf("\n", start + 2);
    return newline < 0 ? text.length : newline;
  }
  const markers = /\/\*|\*\//g;
  markers.lastIndex = start + 2;
  let nesting = 1;
  while (nesting > 0) {
    const marker = markers.exec(text);
    if (!marker) {
      return text.length;
    }
    nesting += marker[0] === "/*" ? 1 : -1;
  }
  return markers.lastIndex;
}

function firstSqlToken(text: string, start = 0): number {
  const whitespace = /[ \t\n\r\f\v]*/y;
  let offset = start;
  while (true) {
    whitespace.lastIndex = offset;
    whitespace.exec(text);
    offset = whitespace.lastIndex;
    if (!text.startsWith("--", offset) && !text.startsWith("/*", offset)) {
      return offset;
    }
    offset = sqlCommentEnd(text, offset);
  }
}

function psqlCommand(text: string, start: number) {
  const commandName = /[^\\ \t\n\r\f\v]*/y;
  commandName.lastIndex = start + 1;
  const name = commandName.exec(text)![0];
  const argsStart = commandName.lastIndex;
  const newline = text.indexOf("\n", argsStart);
  const lineEnd = newline < 0 ? text.length : newline;
  let end = argsStart;
  if (name === "!" || name === "copy") {
    end = lineEnd;
  }
  let quote = "";
  while (end < lineEnd) {
    const ch = text[end]!;
    if (quote) {
      if (ch === "\\" && quote === "'") {
        end++;
      } else if (ch === quote) {
        quote = "";
      }
    } else if (ch === "\\") {
      break;
    } else if (ch === "'" || ch === '"' || ch === "`") {
      quote = ch;
    }
    end++;
  }
  const args = text.slice(argsStart, end).replace(/^[ \t\r\f\v]+|[ \t\r\f\v]+$/g, "");
  if (text.startsWith("\\\\", end)) {
    end += 2;
  }
  return { name, args, end };
}

function literalCondition(args: string): Activity {
  const word = /^(?:([a-z0-9]+)|'([a-z0-9]+)')$/i.exec(args);
  const value = (word?.[1] ?? word?.[2])?.toLowerCase();
  if (!value || value === "o") {
    return "uncertain";
  }
  if (["true", "1", "on", "yes"].some((option) => option.startsWith(value))) {
    return "live";
  }
  if (["false", "0", "off", "no"].some((option) => option.startsWith(value))) {
    return "inactive";
  }
  return "uncertain";
}

function both(left: Activity, right: Activity): Activity {
  if (left === "inactive" || right === "inactive") {
    return "inactive";
  }
  return left === "uncertain" || right === "uncertain" ? "uncertain" : "live";
}

// PostgreSQL admits high-bit bytes in identifiers. Dollar-tag bodies exclude '$'.
const sqlToken =
  /--|\/\*|[Uu]&['"]|[Ee]'|'|"|\$(?:[a-zA-Z_\u0080-\u{10ffff}][a-zA-Z_0-9\u0080-\u{10ffff}]*)?\$|[a-zA-Z_\u0080-\u{10ffff}][a-zA-Z_0-9$\u0080-\u{10ffff}]*|\S/u;

function sqlQuote(delimiter: string): string | undefined {
  if (delimiter.endsWith("'")) {
    return "'";
  }
  if (delimiter.endsWith('"')) {
    return '"';
  }
  if (delimiter.length > 1 && delimiter.startsWith("$")) {
    return "$";
  }
  return undefined;
}

function sqlLiteral(text: string, start: number, delimiter: string, quote: string) {
  const bodyStart = start + delimiter.length;
  let end = bodyStart;
  let bodyEnd = -1;
  const gaps: Replacement[] = [];
  const continuationSpace = /(?:[ \t\n\f\v]+|--[^\n]*)*/y;
  if (quote === "$") {
    bodyEnd = text.indexOf(delimiter, end);
    end = bodyEnd < 0 ? text.length : bodyEnd + delimiter.length;
  } else {
    while (end < text.length) {
      const ch = text[end++];
      if (ch === quote) {
        if (text[end] === quote) {
          end++;
          continue;
        }
        if (quote === "'") {
          continuationSpace.lastIndex = end;
          const space = continuationSpace.exec(text)![0];
          if (text[continuationSpace.lastIndex] === "'" && space.includes("\n")) {
            const next = continuationSpace.lastIndex + 1;
            gaps.push([end - 1 - bodyStart, next - bodyStart, ""]);
            end = next;
            continue;
          }
        }
        bodyEnd = end - 1;
        break;
      } else if (ch === "\\" && delimiter.length === 2) {
        end = Math.min(end + 1, text.length);
      }
    }
  }
  return { bodyStart, bodyEnd, end, gaps };
}

function literalBody(
  text: string,
  delimiter: string,
  quote: string,
  { bodyStart, bodyEnd, gaps }: ReturnType<typeof sqlLiteral>,
  unicodeEscape?: string,
): MappedText | undefined {
  if (bodyEnd < 0 || (/^[Uu]&/.test(delimiter) && !unicodeEscape)) {
    return undefined;
  }
  const raw = {
    text: text.slice(bodyStart, bodyEnd),
    offsetAt: (offset: number) => bodyStart + offset,
  };
  return quote === "$" ? raw : quotedSql(raw, delimiter, gaps, unicodeEscape);
}

function unicodeEscapeClause(text: string, end: number) {
  const token = new RegExp(sqlToken.source, "uy");
  token.lastIndex = firstSqlToken(text, end);
  if (token.exec(text)?.[0].toLowerCase() !== "uescape") {
    return { end, escape: "\\" };
  }

  token.lastIndex = firstSqlToken(text, token.lastIndex);
  const modifier = token.exec(text);
  const quote = modifier && sqlQuote(modifier[0]);
  if (!modifier || !quote || quote === '"' || /^[Uu]&/.test(modifier[0])) {
    return { end };
  }
  const literal = sqlLiteral(text, modifier.index, modifier[0], quote);
  const value = literalBody(text, modifier[0], quote, literal)?.text;
  // PostgreSQL requires the escape character to occupy one byte.
  const escape =
    value && Buffer.byteLength(value) === 1 && !/[a-f0-9+'"\s]/i.test(value) ? value : undefined;
  return { end: literal.end, escape };
}

function sendsSql(name: string): boolean {
  return /^(?:g|gx|gexec|gset)$/.test(name);
}

function psqlCopyFromStdin(args: string): boolean {
  const identifier = /"(?:""|[^"])*"|[a-z_\u0080-\u{10ffff}][a-z0-9_$\u0080-\u{10ffff}]*/iu.source;
  const name = `(?:${identifier})`;
  const columns = `\\(\\s*${name}(?:\\s*,\\s*${name})*\\s*\\)`;
  const target = `(?:binary\\s+)?${name}(?:\\s*\\.\\s*${name})?`;
  return new RegExp(`^${target}(?:\\s*${columns}\\s*|\\s+)from\\s+stdin(?=\\s|;|$)`, "iu").test(
    args,
  );
}

type Conditional = {
  parent: Activity;
  available: Activity;
  selected: Activity;
  survival: Activity;
  mayQuit: boolean;
  mayContinue: boolean;
};

function finishBranch(condition: Conditional) {
  if (condition.selected === "inactive") {
    return;
  }
  condition.mayQuit ||= condition.survival !== "live";
  condition.mayContinue ||= condition.survival !== "inactive";
}

function* excludedSql(
  text: string,
  psql: boolean,
  visit?: (delimiter: string, start: number, first: boolean) => void,
): Generator<ExcludedRange> {
  const tokens = new RegExp(sqlToken.source, "gu");
  let token;
  let previous = "";
  let create: "create" | "or" | "replace" | undefined;
  let routine: "routine" | "do" | undefined;
  let afterArguments = false;
  let language: string | undefined;
  let expectsLanguage = false;
  // LANGUAGE can follow the body. Keep its range in order until the statement ends.
  let pending: ExcludedRange[] = [];
  let candidate: MappedText | undefined;
  const finishStatement = () => {
    const allowed =
      language === "plpgsql" || (routine === "do" ? language === undefined : language === "sql");
    if (allowed && !expectsLanguage && pending[0]) {
      pending[0][2] = candidate;
    }
    const ranges = pending;
    pending = [];
    candidate = undefined;
    create = undefined;
    routine = undefined;
    afterArguments = false;
    expectsLanguage = false;
    language = undefined;
    return ranges;
  };
  let first = true;
  let copy = false;
  let copyFromStdin = false;
  let copyDataStart = -1;
  let depth = 0;
  let activity: Activity = "live";
  const conditions: Conditional[] = [];
  const readCopyData = (end: number) => {
    const newline = text.indexOf("\n", end);
    if (newline >= 0) {
      copyDataStart = newline + 1;
    }
  };
  while ((token = tokens.exec(text))) {
    const delimiter = token[0];
    const start = token.index;
    if (copyDataStart >= 0 && start >= copyDataStart) {
      const marker = /^\\\.$/gm;
      marker.lastIndex = copyDataStart;
      const dataEnd = marker.exec(text) ? marker.lastIndex : text.length;
      yield [copyDataStart, dataEnd];
      tokens.lastIndex = Math.max(start, dataEnd);
      copyDataStart = -1;
      continue;
    }
    let end = tokens.lastIndex;
    let range: ExcludedRange | undefined;
    const quote = sqlQuote(delimiter);
    if (delimiter === "--" || delimiter === "/*") {
      end = sqlCommentEnd(text, start);
      range = [start, end];
    } else if (psql && delimiter === "\\") {
      const { name, args, end: commandEnd } = psqlCommand(text, start);
      end = commandEnd;
      if (name === "if") {
        conditions.push({
          parent: activity,
          available: "live",
          selected: "inactive",
          survival: "live",
          mayQuit: false,
          mayContinue: false,
        });
      }
      const condition = conditions.at(-1);
      if (condition && name === "endif") {
        finishBranch(condition);
        const survival = !condition.mayQuit
          ? "live"
          : condition.mayContinue || condition.available !== "inactive"
            ? "uncertain"
            : "inactive";
        activity = both(condition.parent, survival);
        conditions.pop();
        const parent = conditions.at(-1);
        if (parent) {
          parent.survival = both(parent.survival, survival);
        }
      } else if (condition && (name === "if" || name === "elif" || name === "else")) {
        finishBranch(condition);
        const test = name === "else" ? "live" : literalCondition(args);
        condition.selected = both(condition.available, test);
        condition.survival = "live";
        activity = both(condition.parent, condition.selected);
        condition.available = both(
          condition.available,
          test === "live" ? "inactive" : test === "inactive" ? "live" : "uncertain",
        );
      }
      if (activity !== "inactive" && (name === "q" || name === "quit")) {
        if (activity === "live" || !condition) {
          candidate = undefined;
          yield* finishStatement();
          yield [start, text.length];
          return;
        }
        condition.survival = "inactive";
        activity = "inactive";
      }
      if (activity !== "inactive" && name === "copy" && psqlCopyFromStdin(args)) {
        readCopyData(end);
      }
      if (activity !== "inactive" && (name === "r" || sendsSql(name))) {
        if (name === "r") {
          candidate = undefined;
        } else if (copyFromStdin && depth === 0) {
          readCopyData(end);
        }
        yield* finishStatement();
        first = true;
        copy = false;
        copyFromStdin = false;
        depth = 0;
        previous = "";
      }
      range = [start, end, undefined, activity];
    } else if (quote) {
      const literal = sqlLiteral(text, start, delimiter, quote);
      const modifier = /^[Uu]&/.test(delimiter)
        ? unicodeEscapeClause(text, literal.end)
        : { end: literal.end };
      end = modifier.end;
      range = [quote === '"' ? literal.bodyStart : start, end];
      if (activity !== "inactive") {
        visit?.(delimiter, start, first);
        if (expectsLanguage) {
          language =
            language === undefined
              ? (literalBody(text, delimiter, quote, literal, modifier.escape)?.text ?? "")
              : "";
          expectsLanguage = false;
        } else if (
          quote !== '"' &&
          depth === 0 &&
          (routine === "do" || (routine === "routine" && afterArguments && previous === "as"))
        ) {
          if (pending.length || text[firstSqlToken(text, end)] === ",") {
            candidate = undefined;
          } else {
            candidate = literalBody(text, delimiter, quote, literal, modifier.escape);
          }
          pending.push(range);
          range = undefined;
        }
        create = undefined;
        first = false;
        previous = "";
      }
    } else {
      if (activity === "inactive") {
        continue;
      }
      const word = delimiter.toLowerCase();
      visit?.(word, start, first);
      if (first) {
        copy = word === "copy";
        create = word === "create" ? "create" : undefined;
        if (word === "do") {
          routine = "do";
        }
      } else {
        if (
          (create === "create" || create === "replace") &&
          (word === "function" || word === "procedure")
        ) {
          routine = "routine";
        }
        if (expectsLanguage) {
          language = language === undefined ? word : "";
          expectsLanguage = false;
        } else if (
          depth === 0 &&
          word === "language" &&
          (routine === "do" ||
            (routine === "routine" &&
              afterArguments &&
              !/^(?:returns|setof|type|set|reset|to|=|,|\.|support)$/.test(previous)))
        ) {
          expectsLanguage = true;
        }
        if (word === "or" && create === "create") {
          create = "or";
        } else if (word === "replace" && create === "or") {
          create = "replace";
        } else {
          create = undefined;
        }
      }
      if (copy && depth === 0 && previous === "from" && word === "stdin") {
        copyFromStdin = true;
      }
      if (word === "(") {
        depth++;
      }
      if (word === ")" && --depth === 0 && routine === "routine") {
        afterArguments = true;
      }
      first = word === ";" && depth === 0;
      if (first) {
        yield* finishStatement();
        if (copyFromStdin && depth === 0) {
          readCopyData(end);
        }
        copyFromStdin = false;
        previous = "";
        continue;
      }
      previous = word;
      continue;
    }
    if (range) {
      if (pending.length) {
        pending.push(range);
      } else {
        yield range;
      }
    }
    tokens.lastIndex = end;
  }
  yield* finishStatement();
}

function declarationTerminated(definition: string, anchor: number): boolean | undefined {
  const token = new RegExp(sqlToken.source, "uy");
  token.lastIndex = anchor;
  if (token.exec(definition)?.[0].toLowerCase() !== "create") {
    return undefined;
  }
  let terminated = false;
  const ranges = excludedSql(definition, false, (delimiter) => {
    terminated = delimiter === ";";
  });
  for (const _ of ranges) {
    // Visit tokens even when the definition contains excluded ranges.
  }
  return terminated;
}

function stripHeredocIndent(body: MappedText): MappedText {
  const starts: number[] = [];
  let minimum = Infinity;
  let start = 0;
  for (const line of body.text.split("\n")) {
    const width = /^\p{White_Space}*/u.exec(line)![0].length;
    if (width < line.length) {
      if (!width) {
        return body;
      }
      starts.push(start);
      minimum = Math.min(minimum, width);
    }
    start += line.length + 1;
  }
  return composeMapped(
    body,
    replaceMapped(
      body.text,
      starts.map((start) => [start, start + minimum, ""]),
    ),
  );
}

function hclBody(body: MappedText, quoted: boolean): MappedText | undefined {
  if (quoted && body.text.includes("\n")) {
    return undefined;
  }
  const escapes = quoted
    ? /\$\$\{|%%\{|\$\{|%\{|\\(?:u[0-9a-fA-F]{4}|U[0-9a-fA-F]{8}|.)?/gs
    : /\$\$\{|%%\{|\$\{|%\{/g;
  const replacements: Replacement[] = [];
  for (const { 0: raw, index } of body.text.matchAll(escapes)) {
    let value;
    if (raw === "${" || raw === "%{") {
      return undefined;
    }
    if (raw.startsWith("\\")) {
      const code = raw[1];
      if (raw.length > 2) {
        const point = Number.parseInt(raw.slice(2), 16);
        if (point > 0x10ffff || (point >= 0xd800 && point <= 0xdfff)) {
          return undefined;
        }
        value = String.fromCodePoint(point);
      } else if (code === '"' || code === "\\") {
        value = code;
      } else if (code === "n" || code === "r" || code === "t") {
        value = controlEscapes[code]!;
      } else {
        return undefined;
      }
    } else {
      value = raw.slice(1);
    }
    replacements.push([index, index + raw.length, value]);
  }
  return normalizeLines(composeMapped(body, replaceMapped(body.text, replacements)));
}

function* excludedHcl(text: string): Generator<ExcludedRange> {
  const tokens =
    /#|\/\/|\/\*|"|<<(-?)([\p{L}_][\p{L}\p{N}_-]*)[^\S\n]*\n|[\p{L}_][\p{L}\p{N}_-]*|\S/gu;
  let excludedStart = 0;
  let previous = "";
  let sqlAttribute = false;
  let token;
  while ((token = tokens.exec(text))) {
    const delimiter = token[0];
    let end = tokens.lastIndex;
    const bodyStart = end;
    let bodyEnd = -1;
    if (delimiter === '"') {
      while (end < text.length) {
        const ch = text[end++];
        if (ch === '"') {
          bodyEnd = end - 1;
          break;
        }
        if (ch === "\\") {
          end++;
        }
      }
    } else if (token[2]) {
      while (end < text.length) {
        const lineStart = end;
        const newline = text.indexOf("\n", end);
        const line = text.slice(end, newline < 0 ? text.length : newline);
        end = newline < 0 ? text.length : newline + 1;
        if (line.trim() === token[2]) {
          bodyEnd = lineStart;
          break;
        }
      }
    } else if (delimiter === "#" || delimiter === "//" || delimiter === "/*") {
      const block = delimiter === "/*";
      const close = text.indexOf(block ? "*/" : "\n", end);
      tokens.lastIndex = close < 0 ? text.length : close + (block ? 2 : 0);
      continue;
    } else {
      sqlAttribute = previous === "as" && delimiter === "=";
      previous = delimiter;
      continue;
    }
    if (sqlAttribute && bodyEnd >= 0) {
      const raw = {
        text: text.slice(bodyStart, bodyEnd),
        offsetAt: (offset: number) => bodyStart + offset,
      };
      const body = hclBody(token[1] ? stripHeredocIndent(raw) : raw, delimiter === '"');
      yield [excludedStart, end, body];
      excludedStart = end;
    }
    sqlAttribute = false;
    previous = "";
    tokens.lastIndex = end;
  }
  yield [excludedStart, text.length];
}

function* sourceMatches(
  text: string,
  definition: string,
  sql: boolean,
  anchor: number,
  psql = false,
  terminated?: boolean,
): Generator<OffsetMap | undefined> {
  let offset = text.indexOf(definition);
  if (offset < 0 && !(sql ? /\b(?:function|procedure|do)\b/i : /\bas\b/).test(text)) {
    return;
  }
  const starts = terminated === undefined ? undefined : new Set<number>();
  const visit = starts
    ? (delimiter: string, start: number, first: boolean) => {
        if (delimiter === "create" && (first || !psql)) {
          starts.add(start);
        }
      }
    : undefined;
  const complete = (match: number) => {
    if (!starts) {
      return true;
    }
    if (!starts.has(match + anchor)) {
      return false;
    }
    if (terminated) {
      return true;
    }
    const end = firstSqlToken(text, match + definition.length);
    return (
      end === text.length ||
      text[end] === ";" ||
      (psql && text[end] === "\\" && sendsSql(psqlCommand(text, end).name))
    );
  };
  let activity: Activity = "live";
  const ranges = sql ? excludedSql(text, psql, visit) : excludedHcl(text);
  for (const [start, end, body, nextActivity] of ranges) {
    while (offset >= 0 && offset + anchor < start) {
      const match = offset;
      if (complete(match)) {
        if (activity === "live") {
          yield (index) => match + index;
        }
        if (activity === "uncertain") {
          yield undefined;
        }
      }
      offset = text.indexOf(definition, offset + 1);
    }
    while (offset >= 0 && offset + anchor < end) {
      offset = text.indexOf(definition, offset + 1);
    }
    if (body && activity !== "inactive") {
      for (const map of sourceMatches(body.text, definition, true, anchor, false, terminated)) {
        yield map && activity === "live"
          ? (index, end) => body.offsetAt(map(index, end), end)
          : undefined;
      }
    }
    activity = nextActivity ?? activity;
  }
  while (offset >= 0) {
    const match = offset;
    if (complete(match)) {
      if (activity === "live") {
        yield (index) => match + index;
      }
      if (activity === "uncertain") {
        yield undefined;
      }
    }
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
): Promise<{ document: vscode.TextDocument; offsetAt: OffsetMap } | undefined> {
  const normalized = definition.replace(/\r\n?/g, "\n");
  const anchor = firstSqlToken(normalized);
  const terminated = declarationTerminated(normalized, anchor);
  const matches = (uri: vscode.Uri, text: string) => {
    const sql = uri.path.endsWith(".sql");
    return sourceMatches(text.replace(/\r\n?/g, "\n"), normalized, sql, anchor, sql, terminated);
  };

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

  let match: vscode.Uri | undefined;
  for (const uri of candidates) {
    try {
      const open = vscode.workspace.textDocuments.find(
        (doc) => doc.uri.toString() === uri.toString(),
      );
      const text =
        open?.getText() ??
        (await vscode.workspace.decode(await vscode.workspace.fs.readFile(uri), { uri }));
      for (const offset of matches(uri, text)) {
        if (!offset || match) {
          return undefined;
        }
        match = uri;
      }
    } catch {
      // A migration may have moved while searching.
    }
  }

  if (!match) {
    return undefined;
  }

  try {
    const document = await vscode.workspace.openTextDocument(match);
    const text = document.getText();
    const offsets = matches(match, text);
    const first = offsets.next();
    const map = first.done ? undefined : first.value;
    if (!map || !offsets.next().done) {
      return undefined;
    }

    return {
      document,
      offsetAt: (index, end) =>
        originalOffset(text, map(definition.slice(0, index).replaceAll("\r\n", "\n").length, end)),
    };
  } catch {
    return undefined;
  }
}

export function capturedEvidence(
  snapshot: Snapshot,
  evidenceId: string,
): { evidence: Evidence; sql: string } | undefined {
  const evidence = snapshot.evidence.find((item) => item.id === evidenceId);
  if (!evidence) {
    return;
  }
  const sql = snapshot.definitions.find(
    (definition) => definition.ownerId === evidence.ownerId,
  )?.sql;
  if (sql !== undefined) {
    return { evidence, sql };
  }
}

export async function openEvidence(
  { evidence, sql }: { evidence: Evidence; sql: string },
  canShow: () => boolean,
): Promise<void> {
  const source = sql ? await verifiedSource(sql) : undefined;
  if (!canShow()) {
    return;
  }
  const document =
    source?.document ??
    (await vscode.workspace.openTextDocument({
      language: "sql",
      content: sql,
    }));
  const snippet = evidence.snippet || sql;
  const start = evidence.start ?? uniqueOffset(sql, snippet);
  const end = evidence.end ?? start + snippet.length;
  const positionAt = (index: number, end?: boolean) =>
    document.positionAt(source?.offsetAt(index, end) ?? index);
  const selection =
    start >= 0 ? new vscode.Range(positionAt(start), positionAt(end, end > start)) : undefined;
  if (!canShow()) {
    return;
  }
  await vscode.window.showTextDocument(document, {
    viewColumn: vscode.ViewColumn.Beside,
    preview: true,
    selection,
  });
}
