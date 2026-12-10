// 静态校验 web.html 与 src/web/ 的运行时导入图，确保不混入 Tauri、桌面桥接、数据库、AI、MCP 或终端依赖。
import { parse } from "@babel/parser";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../", import.meta.url));
const toRepoPath = (absPath) => path.relative(root, absPath).replaceAll("\\", "/");
const fromRepoPath = (relPath) => path.resolve(root, relPath);

const FORBIDDEN_PACKAGES = [/^@tauri-apps(?:\/|$)/, /^@xterm(?:\/|$)/];
const FORBIDDEN_MODULES = new Set([
  "src/App.tsx",
  "src/main.tsx",
  "src/bridge.ts",
  "src/AgentPanel.tsx",
  "src/McpPanel.tsx",
  "src/McpToolCatalog.tsx",
  "src/mcpUiBridge.ts",
  "src/mcpWorkspaceBudget.ts",
  "src/hooks/useMcpSync.ts",
  "src/hooks/useWindowChrome.ts",
  "src/components/L3ConfirmBar.tsx",
  "src/PostgisManager.tsx",
  "src/DatabasePanels.tsx",
  "src/databaseRecovery.ts",
  "src/dbChanges.ts",
  "src/AboutSettings.tsx",
  "src/SettingsPage.tsx",
  "src/recoveryWriter.ts",
  "src/workspace.ts",
]);
const FORBIDDEN_MODULE_PATTERN =
  /(?:^|\/)(?:Postgis|Mysql|Database|Mcp|Agent|Terminal)[^/]*\.[jt]sx?$|(?:^|\/)use(?:Mcp|WindowChrome)[^/]*\.[jt]sx?$/i;
const FORBIDDEN_MARKERS = [
  "__TAURI_INTERNALS__",
  "connect_database",
  "connect_mysql_database",
  "codex_agent_start",
  "gis_mcp_set_enabled",
];

function isForbiddenModule(relPath) {
  return FORBIDDEN_MODULES.has(relPath) || FORBIDDEN_MODULE_PATTERN.test(relPath);
}

function isTypeOnlyImport(node) {
  if (node.importKind === "type" || node.importKind === "typeof") return true;
  return (
    Array.isArray(node.specifiers) &&
    node.specifiers.length > 0 &&
    node.specifiers.every(
      (specifier) =>
        specifier.type === "ImportSpecifier" &&
        (specifier.importKind === "type" || specifier.importKind === "typeof"),
    )
  );
}

function isTypeOnlyExport(node) {
  if (node.exportKind === "type") return true;
  return (
    Array.isArray(node.specifiers) &&
    node.specifiers.length > 0 &&
    node.specifiers.every((specifier) => specifier.exportKind === "type")
  );
}

function walkAst(node, visit) {
  if (!node || typeof node !== "object") return;
  visit(node);
  for (const [key, value] of Object.entries(node)) {
    if (
      [
        "loc",
        "tokens",
        "comments",
        "leadingComments",
        "trailingComments",
        "innerComments",
      ].includes(key)
    )
      continue;
    if (Array.isArray(value)) value.forEach((child) => walkAst(child, visit));
    else if (value?.type) walkAst(value, visit);
  }
}

function extractModuleEdges(fileAbs, code) {
  const ast = parse(code, {
    sourceType: "module",
    plugins: ["typescript", "jsx"],
  });
  const edges = [];
  walkAst(ast.program, (node) => {
    if (node.type === "ImportDeclaration" && node.source) {
      edges.push({
        spec: node.source.value,
        typeOnly: isTypeOnlyImport(node),
        line: node.loc?.start.line ?? 0,
      });
    } else if (
      (node.type === "ExportNamedDeclaration" ||
        node.type === "ExportAllDeclaration") &&
      node.source
    ) {
      edges.push({
        spec: node.source.value,
        typeOnly: isTypeOnlyExport(node),
        line: node.loc?.start.line ?? 0,
      });
    } else if (
      node.type === "ImportExpression" &&
      node.source?.type === "StringLiteral"
    ) {
      edges.push({
        spec: node.source.value,
        typeOnly: false,
        line: node.loc?.start.line ?? 0,
      });
    } else if (
      node.type === "CallExpression" &&
      node.callee?.type === "Identifier" &&
      node.callee.name === "require" &&
      node.arguments?.[0]?.type === "StringLiteral"
    ) {
      edges.push({
        spec: node.arguments[0].value,
        typeOnly: false,
        line: node.loc?.start.line ?? 0,
      });
    } else if (
      node.type === "NewExpression" &&
      node.callee?.type === "Identifier" &&
      (node.callee.name === "Worker" || node.callee.name === "SharedWorker") &&
      node.arguments?.[0]?.type === "NewExpression" &&
      node.arguments[0].callee?.name === "URL" &&
      node.arguments[0].arguments?.[0]?.type === "StringLiteral"
    ) {
      edges.push({
        spec: node.arguments[0].arguments[0].value,
        typeOnly: false,
        line: node.loc?.start.line ?? 0,
      });
    }
  });
  return edges;
}

function resolveLocal(fromAbs, spec) {
  const cleanSpec = spec.replace(/[?#].*$/, "");
  const base = cleanSpec.startsWith("/")
    ? fromRepoPath(cleanSpec.slice(1))
    : path.resolve(path.dirname(fromAbs), cleanSpec);
  const candidates = [
    "",
    ".ts",
    ".tsx",
    ".js",
    ".jsx",
    ".mjs",
    ".d.ts",
    "/index.ts",
    "/index.tsx",
    "/index.js",
    "/index.mjs",
  ];
  for (const suffix of candidates) {
    const candidate = base + suffix;
    if (fs.existsSync(candidate) && fs.statSync(candidate).isFile()) {
      return candidate;
    }
  }
  return null;
}

function collectWebHtmlEntries() {
  const htmlPath = fromRepoPath("web.html");
  if (!fs.existsSync(htmlPath)) {
    throw new Error("Missing web.html entry file.");
  }
  const html = fs.readFileSync(htmlPath, "utf8");
  const entries = [];
  const scriptRe = /<script\b[^>]*\bsrc=["']([^"']+)["'][^>]*>/gi;
  let match;
  while ((match = scriptRe.exec(html))) {
    const src = match[1].replace(/[?#].*$/, "");
    if (/^https?:\/\//i.test(src)) continue;
    const rel = src.replace(/^\/+/, "").replace(/^\.\//, "");
    const abs = fromRepoPath(rel);
    if (!fs.existsSync(abs)) {
      throw new Error(`web.html script entry does not exist: ${src}`);
    }
    entries.push(abs);
  }
  if (!entries.length) {
    throw new Error("web.html contains no local module script entries.");
  }
  return entries;
}

function collectWebSourceFiles(dirAbs) {
  const results = [];
  for (const entry of fs.readdirSync(dirAbs, { withFileTypes: true })) {
    const full = path.join(dirAbs, entry.name);
    if (entry.isDirectory()) {
      if (entry.name === "wasm") continue;
      results.push(...collectWebSourceFiles(full));
    } else if (
      /\.(ts|tsx|js|jsx|mjs)$/.test(entry.name) &&
      !/\.(?:test|spec)\.|(?:\.d\.ts)$/.test(entry.name)
    ) {
      results.push(full);
    }
  }
  return results;
}

const errors = [];
const visited = new Set();
const queue = [];
const parentChain = new Map();

function enqueue(fileAbs, chain) {
  const normalized = path.resolve(fileAbs);
  if (visited.has(normalized)) return;
  visited.add(normalized);
  parentChain.set(normalized, chain);
  queue.push(normalized);
}

for (const entry of collectWebHtmlEntries()) {
  enqueue(entry, [`web.html -> ${toRepoPath(entry)}`]);
}
for (const file of collectWebSourceFiles(fromRepoPath("src/web"))) {
  enqueue(file, [toRepoPath(file)]);
}

while (queue.length) {
  const currentAbs = queue.shift();
  const currentRel = toRepoPath(currentAbs);
  const chain = parentChain.get(currentAbs);
  if (!/\.(ts|tsx|js|jsx|mjs)$/.test(currentAbs) || currentAbs.endsWith(".d.ts")) {
    continue;
  }

  const code = fs.readFileSync(currentAbs, "utf8");
  for (const marker of FORBIDDEN_MARKERS) {
    if (code.includes(marker)) {
      errors.push(
        `Forbidden desktop IPC/runtime marker ${JSON.stringify(marker)} in ${currentRel} (chain: ${chain.join(" -> ")})`,
      );
    }
  }

  const edges = extractModuleEdges(currentAbs, code);
  const inWebDir = currentRel.startsWith("src/web/");
  for (const { spec, typeOnly, line } of edges) {
    const isLocal = spec.startsWith(".") || spec.startsWith("/");
    if (!isLocal) {
      if (FORBIDDEN_PACKAGES.some((pattern) => pattern.test(spec))) {
        errors.push(
          `Forbidden package import ${JSON.stringify(spec)} at ${currentRel}:${line} (chain: ${chain.join(" -> ")})`,
        );
      }
      continue;
    }

    const targetAbs = resolveLocal(currentAbs, spec);
    if (!targetAbs) {
      // Generated WASM glue (src/web/wasm/spatial_wasm.js) is built during build:web and has a committed .d.ts.
      const cleanSpec = spec.replace(/[?#].*$/, "");
      const candidateDts = cleanSpec.startsWith("/")
        ? fromRepoPath(`${cleanSpec.slice(1)}.d.ts`)
        : path.resolve(path.dirname(currentAbs), `${cleanSpec}.d.ts`);
      if (fs.existsSync(candidateDts)) continue;
      errors.push(
        `Unresolved relative import ${JSON.stringify(spec)} at ${currentRel}:${line}`,
      );
      continue;
    }

    const targetRel = toRepoPath(targetAbs);
    if ((!typeOnly || inWebDir) && isForbiddenModule(targetRel)) {
      errors.push(
        `Forbidden desktop/DB/AI/MCP/terminal module import ${targetRel} at ${currentRel}:${line} (chain: ${chain.join(" -> ")})`,
      );
      continue;
    }

    if (!typeOnly) {
      enqueue(targetAbs, [...chain, targetRel]);
    }
  }
}

if (errors.length) {
  console.error("Web boundary check failed:\n" + errors.join("\n"));
  process.exitCode = 1;
} else {
  console.log(
    `Web boundary check passed: ${visited.size} runtime files reachable from web.html and src/web, zero desktop/DB/AI/MCP/terminal imports.`,
  );
}
