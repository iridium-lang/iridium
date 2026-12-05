"use strict";

const vscode = require("vscode");
const { execFile } = require("child_process");

const KEYWORDS = [
  "and", "break", "continue", "do", "else", "elseif", "end", "false",
  "for", "function", "if", "in", "is", "local", "match", "nil", "not",
  "or", "repeat", "return", "then", "true", "try", "type", "until",
  "while", "with", "case"
];

const TYPES = [
  { name: "int", doc: "64-bit signed integer" },
  { name: "float", doc: "64-bit IEEE-754 floating-point number" },
  { name: "bool", doc: "Boolean (`true` or `false`)" },
  { name: "string", doc: "UTF-8 string" },
  { name: "number", doc: "Numeric type (`int` or `float`)" },
  { name: "void", doc: "Unit / no return value" },
  { name: "any", doc: "Dynamic / any type" }
];

const BUILTINS = [
  {
    name: "print",
    snippet: "print(${1:value})",
    sig: "print(...values)",
    doc: "Print values to standard output separated by tabs."
  },
  {
    name: "tostring",
    snippet: "tostring(${1:value})",
    sig: "tostring(value) -> string",
    doc: "Convert a value to its string representation."
  },
  {
    name: "tonumber",
    snippet: "tonumber(${1:text})",
    sig: "tonumber(text: string) -> int | float | nil",
    doc: "Parse a string into a number, or return `nil` if invalid."
  },
  {
    name: "copy",
    snippet: "copy(${1:value})",
    sig: "copy(value: T) -> T",
    doc: "Create an explicit deep copy of an owned value without moving the original."
  },
  {
    name: "type_of",
    snippet: "type_of(${1:value})",
    sig: "type_of(value) -> string",
    doc: "Return the runtime type name of a value as a string."
  },
  {
    name: "ipairs",
    snippet: "ipairs(${1:xs})",
    sig: "ipairs(xs: T[])",
    doc: "Iterate over array indices and values in `for i, v in ipairs(xs) do`."
  },
  {
    name: "pairs",
    snippet: "pairs(${1:tbl})",
    sig: "pairs(tbl)",
    doc: "Iterate over record/table keys and values in `for k, v in pairs(tbl) do`."
  },
  {
    name: "require",
    snippet: "require(\"${1:./module}\")",
    sig: "require(path: string) -> Module",
    doc: "Import exports from a local Iridium module using a static path."
  },
  {
    name: "shared",
    snippet: "shared(${1:value})",
    sig: "shared(value: T) -> shared<T>",
    doc: "Wrap an owned value in a reference-counted shared handle."
  },
  {
    name: "fail",
    snippet: "fail(${1:\"message\"})",
    sig: "fail(message: string) -> fail",
    doc: "Construct a typed failure value to return from a fallible function."
  }
];

const STDLIB = {
  string: [
    { name: "len", snippet: "len(${1:s})", sig: "string.len(s: string) -> int", doc: "Return the number of Unicode code points in `s`.", method: true },
    { name: "sub", snippet: "sub(${1:s}, ${2:i}, ${3:j})", sig: "string.sub(s: string, i: int, j?: int) -> string", doc: "Return 1-based code-point slice of `s` from `i` to `j`.", method: true },
    { name: "upper", snippet: "upper(${1:s})", sig: "string.upper(s: string) -> string", doc: "Convert ASCII/Unicode letters to uppercase.", method: true },
    { name: "lower", snippet: "lower(${1:s})", sig: "string.lower(s: string) -> string", doc: "Convert ASCII/Unicode letters to lowercase.", method: true },
    { name: "rep", snippet: "rep(${1:s}, ${2:n})", sig: "string.rep(s: string, n: int) -> string", doc: "Repeat string `s` `n` times.", method: true },
    { name: "find", snippet: "find(${1:s}, ${2:pattern})", sig: "string.find(s: string, pattern: string) -> int?", doc: "Find the 1-based code-point index of `pattern` in `s`, or `nil`.", method: true },
    { name: "format", snippet: "format(${1:fmt}, ${2:args})", sig: "string.format(fmt: string, ...args) -> string", doc: "Format a string using `{}` placeholders.", method: false },
    { name: "byte", snippet: "byte(${1:s}, ${2:i})", sig: "string.byte(s: string, i?: int) -> int", doc: "Return the numeric code point at 1-based index `i`.", method: true },
    { name: "char", snippet: "char(${1:code})", sig: "string.char(code: int) -> string", doc: "Return a 1-character string from a Unicode code point.", method: false },
    { name: "starts", snippet: "starts(${1:s}, ${2:prefix})", sig: "string.starts(s: string, prefix: string) -> bool", doc: "Return `true` if `s` starts with `prefix`.", method: true },
    { name: "ends", snippet: "ends(${1:s}, ${2:suffix})", sig: "string.ends(s: string, suffix: string) -> bool", doc: "Return `true` if `s` ends with `suffix`.", method: true },
    { name: "trim", snippet: "trim(${1:s})", sig: "string.trim(s: string) -> string", doc: "Strip leading and trailing whitespace.", method: true },
    { name: "split", snippet: "split(${1:s}, ${2:sep})", sig: "string.split(s: string, sep: string) -> string[]", doc: "Split `s` by `sep` into an array of strings.", method: true }
  ],
  math: [
    { name: "pi", snippet: "pi", sig: "math.pi: float", doc: " Archimedes' constant (3.141592653589793).", isConst: true },
    { name: "e", snippet: "e", sig: "math.e: float", doc: "Euler's number (2.718281828459045).", isConst: true },
    { name: "abs", snippet: "abs(${1:x})", sig: "math.abs(x: number) -> number", doc: "Absolute value of `x`.", method: true },
    { name: "floor", snippet: "floor(${1:x})", sig: "math.floor(x: float) -> int", doc: "Largest integer less than or equal to `x`.", method: true },
    { name: "ceil", snippet: "ceil(${1:x})", sig: "math.ceil(x: float) -> int", doc: "Smallest integer greater than or equal to `x`.", method: true },
    { name: "sqrt", snippet: "sqrt(${1:x})", sig: "math.sqrt(x: float) -> float", doc: "Square root of `x`.", method: true },
    { name: "min", snippet: "min(${1:a}, ${2:b})", sig: "math.min(a: number, b: number, ...) -> number", doc: "Minimum of the given numbers.", method: false },
    { name: "max", snippet: "max(${1:a}, ${2:b})", sig: "math.max(a: number, b: number, ...) -> number", doc: "Maximum of the given numbers.", method: false },
    { name: "pow", snippet: "pow(${1:base}, ${2:exp})", sig: "math.pow(base: number, exp: number) -> number", doc: "Raise `base` to `exp`.", method: true },
    { name: "sin", snippet: "sin(${1:x})", sig: "math.sin(x: float) -> float", doc: "Sine of `x` (radians).", method: true },
    { name: "cos", snippet: "cos(${1:x})", sig: "math.cos(x: float) -> float", doc: "Cosine of `x` (radians).", method: true },
    { name: "tan", snippet: "tan(${1:x})", sig: "math.tan(x: float) -> float", doc: "Tangent of `x` (radians).", method: true },
    { name: "random", snippet: "random(${1:low}, ${2:high})", sig: "math.random(low?: int, high?: int) -> number", doc: "Deterministic pseudo-random number.", method: false },
    { name: "random_seed", snippet: "random_seed(${1:seed})", sig: "math.random_seed(seed: int) -> void", doc: "Seed the pseudo-random number generator.", method: false },
    { name: "wrapping_add", snippet: "wrapping_add(${1:a}, ${2:b})", sig: "math.wrapping_add(a: int, b: int) -> int", doc: "Wrapping 64-bit integer addition.", method: false },
    { name: "wrapping_sub", snippet: "wrapping_sub(${1:a}, ${2:b})", sig: "math.wrapping_sub(a: int, b: int) -> int", doc: "Wrapping 64-bit integer subtraction.", method: false },
    { name: "wrapping_mul", snippet: "wrapping_mul(${1:a}, ${2:b})", sig: "math.wrapping_mul(a: int, b: int) -> int", doc: "Wrapping 64-bit integer multiplication.", method: false },
    { name: "checked_add", snippet: "checked_add(${1:a}, ${2:b})", sig: "math.checked_add(a: int, b: int) -> int?", doc: "Checked integer addition; returns `nil` on overflow.", method: false },
    { name: "checked_sub", snippet: "checked_sub(${1:a}, ${2:b})", sig: "math.checked_sub(a: int, b: int) -> int?", doc: "Checked integer subtraction; returns `nil` on overflow.", method: false },
    { name: "checked_mul", snippet: "checked_mul(${1:a}, ${2:b})", sig: "math.checked_mul(a: int, b: int) -> int?", doc: "Checked integer multiplication; returns `nil` on overflow.", method: false }
  ],
  table: [
    { name: "insert", snippet: "insert(${1:xs}, ${2:value})", sig: "table.insert(xs: T[], value: T)", doc: "Append `value` to array `xs` in place.", method: true },
    { name: "append", snippet: "append(${1:value})", sig: "xs:append(value: T)", doc: "Method-form alias for `table.insert(xs, value)`.", methodOnly: true },
    { name: "remove", snippet: "remove(${1:xs}, ${2:index})", sig: "table.remove(xs: T[], index: int) -> T", doc: "Remove and return the element at 1-based `index`.", method: true },
    { name: "sort", snippet: "sort(${1:xs})", sig: "table.sort(xs: T[])", doc: "Sort array `xs` in ascending order in place.", method: true },
    { name: "concat", snippet: "concat(${1:xs}, ${2:sep})", sig: "table.concat(xs: T[], sep?: string) -> string", doc: "Join array elements into a string separated by `sep`.", method: true },
    { name: "map", snippet: "map(${1:xs}, ${2:fn})", sig: "table.map(xs: T[], fn: (T) -> U) -> U[]", doc: "Return a new array by applying `fn` to each element.", method: true },
    { name: "filter", snippet: "filter(${1:xs}, ${2:pred})", sig: "table.filter(xs: T[], pred: (T) -> bool) -> T[]", doc: "Return a new array of elements matching `pred`.", method: true },
    { name: "contains", snippet: "contains(${1:xs}, ${2:value})", sig: "table.contains(xs: T[], value: T) -> bool", doc: "Return `true` if `xs` contains `value`.", method: true },
    { name: "reverse", snippet: "reverse(${1:xs})", sig: "table.reverse(xs: T[])", doc: "Reverse array `xs` in place.", method: true }
  ]
};

/**
 * Fuzzy subsequence scorer.
 * Returns a positive score (higher is better) if `query` is a subsequence of
 * `candidate`, or `null` otherwise. Empty query matches everything with score 1.
 */
function fuzzyScore(query, candidate) {
  if (!query) return 1;
  const q = query.toLowerCase();
  const c = candidate.toLowerCase();
  if (c === q) return 10000;
  if (c.startsWith(q)) return 5000 - (c.length - q.length);

  let qi = 0;
  let score = 0;
  let consecutive = 0;
  let lastIdx = -2;

  for (let ci = 0; ci < c.length && qi < q.length; ci++) {
    if (c[ci] === q[qi]) {
      let bonus = 10;
      if (ci === 0 || c[ci - 1] === "_" || c[ci - 1] === "." || c[ci - 1] === ":") {
        bonus += 25;
      }
      if (candidate[ci] !== c[ci] && ci > 0 && candidate[ci - 1] === c[ci - 1]) {
        bonus += 20; // camelCase boundary
      }
      if (ci === lastIdx + 1) {
        consecutive += 1;
        bonus += 15 * consecutive;
      } else {
        consecutive = 0;
      }
      score += bonus - ci * 0.1;
      lastIdx = ci;
      qi++;
    }
  }

  return qi === q.length ? Math.max(1, Math.round(score)) : null;
}

/**
 * Convert a numeric score into a lexicographically sortable string where
 * higher scores sort first.
 */
function scoreToSortText(score, label) {
  const inverted = Math.max(0, 99999 - Math.min(99999, score));
  return String(inverted).padStart(5, "0") + "_" + label;
}

/**
 * Extract functions, methods, locals, parameters, and types from an Iridium document.
 */
function extractDocumentSymbols(text) {
  const symbols = new Map();
  const add = (name, kind, detail) => {
    if (!name || KEYWORDS.includes(name)) return;
    if (!symbols.has(name)) {
      symbols.set(name, { name, kind, detail });
    }
  };

  const fnMethodRe = /\b(?:local\s+)?function\s+([A-Za-z_][A-Za-z0-9_]*)[.:]([A-Za-z_][A-Za-z0-9_]*)\s*\(([^)]*)\)/g;
  let m;
  while ((m = fnMethodRe.exec(text)) !== null) {
    const ns = m[1];
    const fn = m[2];
    const params = m[3].trim();
    add(ns, vscode.CompletionItemKind.Class, "namespace");
    add(fn, vscode.CompletionItemKind.Method, `${ns}:${fn}(${params})`);
    add(`${ns}.${fn}`, vscode.CompletionItemKind.Method, `${ns}.${fn}(${params})`);
    for (const rawParam of params.split(",")) {
      const p = rawParam.split(":")[0].trim();
      if (p && p !== "_") add(p, vscode.CompletionItemKind.Variable, "parameter");
    }
  }

  const fnRe = /\b(?:local\s+)?function\s+([A-Za-z_][A-Za-z0-9_]*)\s*\(([^)]*)\)/g;
  while ((m = fnRe.exec(text)) !== null) {
    const fn = m[1];
    const params = m[2].trim();
    add(fn, vscode.CompletionItemKind.Function, `function ${fn}(${params})`);
    for (const rawParam of params.split(",")) {
      const p = rawParam.split(":")[0].trim();
      if (p && p !== "_") add(p, vscode.CompletionItemKind.Variable, "parameter");
    }
  }

  const localRe = /\blocal\s+([A-Za-z_][A-Za-z0-9_]*(?:\s*,\s*[A-Za-z_][A-Za-z0-9_]*)*)/g;
  while ((m = localRe.exec(text)) !== null) {
    for (const part of m[1].split(",")) {
      const v = part.trim();
      if (v && v !== "_" && v !== "function") {
        add(v, vscode.CompletionItemKind.Variable, "local variable");
      }
    }
  }

  const typeRe = /\btype\s+([A-Za-z_][A-Za-z0-9_]*)\s*=\s*([^\n]+)/g;
  while ((m = typeRe.exec(text)) !== null) {
    add(m[1], vscode.CompletionItemKind.Struct, `type ${m[1]}`);
    const variants = m[2].split("|");
    for (const v of variants) {
      const vm = v.trim().match(/^([A-Za-z_][A-Za-z0-9_]*)/);
      if (vm) add(vm[1], vscode.CompletionItemKind.Constructor, `variant of ${m[1]}`);
    }
  }

  const fieldRe = /\bself\.([A-Za-z_][A-Za-z0-9_]*)\b/g;
  while ((m = fieldRe.exec(text)) !== null) {
    add(m[1], vscode.CompletionItemKind.Field, "field on self");
  }

  return Array.from(symbols.values());
}

function makeItem(label, kind, detail, doc, insertText, isSnippet, query) {
  const score = fuzzyScore(query, label);
  if (score === null) return null;
  const item = new vscode.CompletionItem(label, kind);
  if (detail) item.detail = detail;
  if (doc) item.documentation = new vscode.MarkdownString(doc);
  if (insertText) {
    item.insertText = isSnippet
      ? new vscode.SnippetString(insertText)
      : insertText;
  }
  item.filterText = label;
  item.sortText = scoreToSortText(score, label);
  return item;
}

function stripMethodFirstArg(snippet) {
  // Turn `sub(${1:s}, ${2:i}, ${3:j})` into `sub(${1:i}, ${2:j})`
  const idx = snippet.indexOf("(");
  if (idx === -1) return snippet;
  const name = snippet.slice(0, idx);
  const inside = snippet.slice(idx + 1, -1);
  const parts = inside.split(",").map((p) => p.trim());
  if (parts.length <= 1) return `${name}()`;
  const rest = parts.slice(1).map((p, i) =>
    p.replace(/\$\{\d+:/g, `\${${i + 1}:`)
  );
  return `${name}(${rest.join(", ")})`;
}

class IridiumCompletionProvider {
  provideCompletionItems(document, position) {
    const linePrefix = document.lineAt(position).text.slice(0, position.character);

    // 1. Namespace member completion: `string.xxx`, `math.xxx`, `table.xxx`
    const nsMatch = linePrefix.match(/\b(string|math|table)\.([A-Za-z0-9_]*)$/);
    if (nsMatch) {
      const ns = nsMatch[1];
      const partial = nsMatch[2] || "";
      const items = [];
      for (const entry of STDLIB[ns]) {
        if (entry.methodOnly) continue;
        const kind = entry.isConst
          ? vscode.CompletionItemKind.Constant
          : vscode.CompletionItemKind.Function;
        const item = makeItem(
          entry.name,
          kind,
          entry.sig,
          entry.doc,
          entry.snippet,
          !entry.isConst,
          partial
        );
        if (item) items.push(item);
      }
      return items;
    }

    // 2. Method-call completion: `expr:xxx` or `expr.xxx`
    const methodMatch = linePrefix.match(/[A-Za-z0-9_)\]}]([.:])([A-Za-z0-9_]*)$/);
    if (methodMatch) {
      const partial = methodMatch[2] || "";
      const items = [];
      const seen = new Set();

      for (const ns of Object.keys(STDLIB)) {
        for (const entry of STDLIB[ns]) {
          if (!entry.method && !entry.methodOnly) continue;
          if (seen.has(entry.name)) continue;
          seen.add(entry.name);
          const mSnippet = entry.methodOnly
            ? entry.snippet
            : stripMethodFirstArg(entry.snippet);
          const item = makeItem(
            entry.name,
            vscode.CompletionItemKind.Method,
            entry.sig,
            entry.doc,
            mSnippet,
            true,
            partial
          );
          if (item) items.push(item);
        }
      }

      for (const sym of extractDocumentSymbols(document.getText())) {
        if (
          sym.kind === vscode.CompletionItemKind.Method ||
          sym.kind === vscode.CompletionItemKind.Field
        ) {
          if (seen.has(sym.name)) continue;
          seen.add(sym.name);
          const item = makeItem(sym.name, sym.kind, sym.detail, null, null, false, partial);
          if (item) items.push(item);
        }
      }
      return items;
    }

    // 3. General fuzzy dropdown autocomplete
    const wordMatch = linePrefix.match(/([A-Za-z_][A-Za-z0-9_.]*)$/);
    const query = wordMatch ? wordMatch[1] : "";
    const items = [];
    const seen = new Set();

    // Document symbols first (highest relevance for local identifiers)
    for (const sym of extractDocumentSymbols(document.getText())) {
      if (seen.has(sym.name)) continue;
      seen.add(sym.name);
      const item = makeItem(sym.name, sym.kind, sym.detail, null, null, false, query);
      if (item) items.push(item);
    }

    // Built-in functions
    for (const b of BUILTINS) {
      seen.add(b.name);
      const item = makeItem(
        b.name,
        vscode.CompletionItemKind.Function,
        b.sig,
        b.doc,
        b.snippet,
        true,
        query
      );
      if (item) items.push(item);
    }

    // Stdlib namespaces + full dotted names (enables fuzzy typing like `strup` -> `string.upper`)
    for (const ns of Object.keys(STDLIB)) {
      const nsItem = makeItem(
        ns,
        vscode.CompletionItemKind.Module,
        `Iridium stdlib \`${ns}\``,
        `Standard library \`${ns}\` namespace.`,
        null,
        false,
        query
      );
      if (nsItem) items.push(nsItem);

      for (const entry of STDLIB[ns]) {
        if (entry.methodOnly) continue;
        const fullName = `${ns}.${entry.name}`;
        const fullSnippet = `${ns}.${entry.snippet}`;
        const kind = entry.isConst
          ? vscode.CompletionItemKind.Constant
          : vscode.CompletionItemKind.Function;
        const item = makeItem(
          fullName,
          kind,
          entry.sig,
          entry.doc,
          fullSnippet,
          !entry.isConst,
          query
        );
        if (item) items.push(item);
      }
    }

    // Primitive types
    for (const t of TYPES) {
      if (seen.has(t.name)) continue;
      seen.add(t.name);
      const item = makeItem(
        t.name,
        vscode.CompletionItemKind.TypeParameter,
        "type",
        t.doc,
        null,
        false,
        query
      );
      if (item) items.push(item);
    }

    // Keywords
    for (const kw of KEYWORDS) {
      if (seen.has(kw)) continue;
      const item = makeItem(
        kw,
        vscode.CompletionItemKind.Keyword,
        "keyword",
        null,
        null,
        false,
        query
      );
      if (item) items.push(item);
    }

    return items;
  }
}

class IridiumHoverProvider {
  provideHover(document, position) {
    const range = document.getWordRangeAtPosition(position, /[A-Za-z_][A-Za-z0-9_.]*/);
    if (!range) return null;
    const word = document.getText(range);

    for (const b of BUILTINS) {
      if (b.name === word) {
        return new vscode.Hover(
          new vscode.MarkdownString(`\`\`\`lua\n${b.sig}\n\`\`\`\n${b.doc}`)
        );
      }
    }

    const parts = word.split(".");
    if (parts.length === 2 && STDLIB[parts[0]]) {
      const entry = STDLIB[parts[0]].find((e) => e.name === parts[1]);
      if (entry) {
        return new vscode.Hover(
          new vscode.MarkdownString(`\`\`\`lua\n${entry.sig}\n\`\`\`\n${entry.doc}`)
        );
      }
    }

    for (const t of TYPES) {
      if (t.name === word) {
        return new vscode.Hover(new vscode.MarkdownString(`**${t.name}** — ${t.doc}`));
      }
    }

    return null;
  }
}

function runDiagnostics(document, collection) {
  if (document.languageId !== "iridium" || document.uri.scheme !== "file") return;
  const config = vscode.workspace.getConfiguration("iridium");
  if (!config.get("diagnostics.enable", true)) {
    collection.delete(document.uri);
    return;
  }
  const compiler = config.get("compilerPath", "ir") || "ir";

  execFile(
    compiler,
    ["check", document.uri.fsPath, "--error-format=json"],
    { timeout: 5000 },
    (_err, stdout) => {
      if (!stdout) {
        collection.delete(document.uri);
        return;
      }
      const diags = [];
      for (const line of stdout.split(/\r?\n/)) {
        const trimmed = line.trim();
        if (!trimmed.startsWith("{")) continue;
        try {
          const obj = JSON.parse(trimmed);
          const span = obj.span || (obj.labels && obj.labels[0] && obj.labels[0].span);
          const lineNum = Math.max(0, ((span && span.line) || 1) - 1);
          const colNum = Math.max(0, ((span && span.col) || 1) - 1);
          const len = Math.max(1, (span && span.len) || 1);
          const sev =
            obj.severity === "warning"
              ? vscode.DiagnosticSeverity.Warning
              : vscode.DiagnosticSeverity.Error;
          const msg = obj.code ? `[${obj.code}] ${obj.message}` : obj.message;
          const d = new vscode.Diagnostic(
            new vscode.Range(lineNum, colNum, lineNum, colNum + len),
            msg,
            sev
          );
          d.source = "iridium";
          diags.push(d);
        } catch {
          // ignore non-JSON lines
        }
      }
      collection.set(document.uri, diags);
    }
  );
}

function activate(context) {
  const selector = { language: "iridium" };

  context.subscriptions.push(
    vscode.languages.registerCompletionItemProvider(
      selector,
      new IridiumCompletionProvider(),
      ".",
      ":",
      "_"
    ),
    vscode.languages.registerHoverProvider(selector, new IridiumHoverProvider())
  );

  const diagCollection = vscode.languages.createDiagnosticCollection("iridium");
  context.subscriptions.push(diagCollection);

  context.subscriptions.push(
    vscode.workspace.onDidOpenTextDocument((doc) => runDiagnostics(doc, diagCollection)),
    vscode.workspace.onDidSaveTextDocument((doc) => runDiagnostics(doc, diagCollection)),
    vscode.workspace.onDidCloseTextDocument((doc) => diagCollection.delete(doc.uri))
  );

  for (const doc of vscode.workspace.textDocuments) {
    runDiagnostics(doc, diagCollection);
  }
}

function deactivate() {}

module.exports = {
  activate,
  deactivate,
  fuzzyScore,
  extractDocumentSymbols
};
