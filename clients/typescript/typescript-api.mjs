import { lstatSync, readFileSync, readdirSync } from "node:fs";
import nodePath, { dirname, posix, resolve } from "node:path";
import { URL } from "node:url";
import ts from "typescript";

const MIB = 1024 * 1024;
const PACKAGE_ROOT = "/pkg";
const WORKSPACE_ROOT = "/ws";
const LIB_ROOT = "/lib";
export const MAX_FILES = 256;
export const MAX_BYTES = 8 * MIB;

const printer = ts.createPrinter({ removeComments: true, newLine: ts.NewLineKind.LineFeed });
const config = JSON.parse(readFileSync(new URL("./tsconfig.base.json", import.meta.url), "utf8")).compilerOptions;

const settings = ts.convertCompilerOptionsFromJson(config, "/");
export const LIB_DIR = dirname(ts.getDefaultLibFilePath(settings.options));
const libraries = new Map();

function cleanSegment(segment) {
  return Boolean(segment) && segment !== "." && segment !== ".." && !segment.includes("\\");
}

function isPackagePath(value) {
  return typeof value === "string" && value.startsWith("./") && value.slice(2).split("/").every(cleanSegment);
}

function packagePath(base, value) {
  return base + "/" + value.slice(2);
}

export function toNative(virtualPath, mounts, path = nodePath) {
  const mount = Object.keys(mounts)
    .filter((root) => virtualPath === root || virtualPath.startsWith(root + "/"))
    .sort((a, b) => b.length - a.length)[0];
  const segments = mount === undefined ? [] : virtualPath.slice(mount.length).split("/").slice(1);
  const clean = segments.every(cleanSegment);
  if (mount === undefined || !clean) throw new Error("unsupported virtual path " + virtualPath);
  return path.join(mounts[mount], ...segments);
}

export function nativeFs(mounts) {
  return {
    lstat: (path) => lstatSync(toNative(path, mounts)),
    readdir: (path) => readdirSync(toNative(path, mounts), { withFileTypes: true }),
    read: (path) => readFileSync(toNative(path, mounts), "utf8"),
  };
}

function byName(a, b) {
  return a.name < b.name ? -1 : a.name > b.name ? 1 : 0;
}

function readPackage(fs, workspace) {
  const root = PACKAGE_ROOT;
  let count = 0;
  let bytes = 0;
  function account(file) {
    const stat = fs.lstat(file);
    if (!stat.isFile()) throw new Error("expected a regular file: " + file);
    if (++count > MAX_FILES) throw new Error(`package exceeds ${MAX_FILES} files`);
    bytes += stat.size;
    if (bytes > MAX_BYTES) throw new Error(`package exceeds ${MAX_BYTES / MIB} MiB`);
  }
  const metadata = posix.join(root, "package.json");
  account(metadata);
  const { name, type, main, types, exports } = JSON.parse(fs.read(metadata));
  if (name !== "@pavia/client" || type !== "module" || !exports?.["."]) {
    throw new Error("expected @pavia/client with ESM exports and a root entry");
  }
  const files = new Map();
  function visit(dir) {
    if (!fs.lstat(dir).isDirectory()) throw new Error("expected a directory: " + dir);
    for (const item of fs.readdir(dir).sort(byName)) {
      const file = posix.join(dir, item.name);
      if (item.isDirectory()) visit(file);
      else {
        account(file);
        if (file.endsWith(".d.ts") || file.endsWith(".js")) files.set(file, fs.read(file));
      }
    }
  }
  visit(posix.join(root, "dist"));
  const inventory = [JSON.stringify({ name, type, main, types })];
  const entries = [];
  for (const key of Object.keys(exports).sort()) {
    if (key !== "." && !/^\.\/[a-z0-9-]+$/.test(key)) throw new Error("unsupported entry " + key);
    if (key === "./index" || key === "./files") throw new Error("listing collision for " + key);
    const targets = exports[key];
    const source = targets?.["@pavia/source"];
    if (typeof source !== "string" || !/^\.\/src\/[\w/-]+\.ts$/.test(source) || !isPackagePath(source) ||
      Object.keys(targets).length !== 3) {
      throw new Error("unsupported conditions for " + key);
    }
    if (workspace) {
      const parts = posix.dirname(source).slice(2).split("/");
      for (let depth = 1; depth <= parts.length; depth++) {
        const path = packagePath(WORKSPACE_ROOT, "./" + parts.slice(0, depth).join("/"));
        if (!fs.lstat(path).isDirectory()) throw new Error("missing source directory " + path);
      }
      account(packagePath(WORKSPACE_ROOT, source));
    }
    function entryTarget(value, suffix) {
      if (!isPackagePath(value) || !value.endsWith(suffix) || !files.has(packagePath(root, value))) {
        throw new Error("missing or unsupported " + key + " target: " + value);
      }
      return packagePath(root, value);
    }
    inventory.push(key + " " + JSON.stringify(targets));
    entries.push({
      key, name: key === "." ? "index" : key.slice(2),
      types: entryTarget(targets.types, ".d.ts"), runtime: entryTarget(targets.default, ".js"),
    });
  }
  for (const file of [main, types]) {
    if (!isPackagePath(file) || !files.has(packagePath(root, file))) throw new Error("missing target " + file);
  }
  return { entries, files, inventory };
}

function check(diagnostics) {
  if (diagnostics.length) {
    throw new Error(diagnostics.map((d) => ts.flattenDiagnosticMessageText(d.messageText, "\n")).join("\n"));
  }
}

function graph(fs, files, js) {
  const options = {
    ...settings.options, customConditions: [], types: [], skipLibCheck: false, skipDefaultLibCheck: true,
    allowJs: js, noLib: js, lib: js ? undefined : settings.options.lib, noEmit: true,
  };
  const names = [...files.keys()].filter((file) => file.endsWith(js ? ".js" : ".d.ts"));
  const dirs = new Set([LIB_ROOT, ...names.map((name) => posix.dirname(name))]);
  const sources = new Set(names);
  const host = {
    getDefaultLibLocation: () => LIB_ROOT,
    getDefaultLibFileName: (compilerOptions) => LIB_ROOT + "/" + ts.getDefaultLibFileName(compilerOptions),
    getCurrentDirectory: () => "/",
    getCanonicalFileName: (file) => file,
    useCaseSensitiveFileNames: () => true,
    getNewLine: () => "\n",
    getDirectories: () => [],
    realpath: (file) => file,
    writeFile: () => {
      throw new Error("unexpected write");
    },
    directoryExists: (dir) => dirs.has(dir),
    fileExists: (file) => sources.has(file),
    readFile: (file) => sources.has(file) ? files.get(file) : undefined,
    getSourceFile: (file, target) => {
      if (sources.has(file)) return ts.createSourceFile(file, files.get(file), target, true);
      if (posix.dirname(file) !== LIB_ROOT || !/\/lib\.[\w.-]+\.d\.ts$/.test(file)) return;
      if (!libraries.has(file)) libraries.set(file, ts.createSourceFile(file, fs.read(file), target, true));
      return libraries.get(file);
    },
  };
  const program = ts.createProgram(names, options, host);
  check(program.getSyntacticDiagnostics());
  if (!js) check(program.getSemanticDiagnostics());
  const checker = program.getTypeChecker();
  if (js) {
    for (const file of names) {
      for (const node of program.getSourceFile(file).statements) {
        if (!ts.isExportDeclaration(node) && !ts.isImportDeclaration(node)) continue;
        if (node.moduleSpecifier && !checker.getSymbolAtLocation(node.moduleSpecifier)) {
          throw new Error("missing runtime module " + node.moduleSpecifier.text);
        }
      }
    }
  }
  function exportsOf(file) {
    const source = program.getSourceFile(file);
    const module = checker.getSymbolAtLocation(source);
    if (!module) throw new Error("missing module " + file);
    return checker.getExportsOfModule(module).sort(byName);
  }
  function resolveAlias(symbol, file) {
    const resolved = symbol?.flags & ts.SymbolFlags.Alias ? checker.getAliasedSymbol(symbol) : symbol;
    if (resolved?.flags & ts.SymbolFlags.Module &&
        resolved.declarations?.some((decl) => sources.has(decl.getSourceFile().fileName))) {
      const node = symbol.declarations?.[0];
      const kind = node && ts.isNamespaceImport(node) ? "namespace import" : "module";
      const source = node?.getSourceFile()?.fileName ?? file;
      throw new Error("unsupported " + kind + " " + symbol.name + " in " + source);
    }
    return resolved;
  }
  return { checker, program, exportsOf, resolveAlias, names };
}

function exportsValue(types, source, symbol, seen = new Set()) {
  const { checker } = types;
  function follow(specifier, name) {
    const next = checker.getSymbolAtLocation(specifier)?.valueDeclaration;
    if (!next) throw new Error("unresolved export from " + specifier.text);
    const member = types.exportsOf(next.fileName).find((item) => item.name === name);
    return member && exportsValue(types, next, member, seen);
  }
  const decl = symbol.declarations?.find((node) => node.getSourceFile() === source);
  if (!decl) {
    if (seen.has(source)) return false;
    seen.add(source);
    return source.statements.some((node) => ts.isExportDeclaration(node) &&
      !node.exportClause && !node.isTypeOnly && follow(node.moduleSpecifier, symbol.name));
  }
  if (!(symbol.flags & ts.SymbolFlags.Alias)) return Boolean(symbol.flags & ts.SymbolFlags.Value);
  if (seen.has(symbol) || ts.isTypeOnlyImportOrExportDeclaration(decl)) return false;
  seen.add(symbol);
  if (ts.isExportSpecifier(decl) || ts.isImportSpecifier(decl)) {
    const parent = decl.parent.parent;
    const from = ts.isImportClause(parent) ? parent.parent.moduleSpecifier : parent.moduleSpecifier;
    if (from) return follow(from, (decl.propertyName ?? decl.name).text);
  }
  const local = checker.getImmediateAliasedSymbol(symbol);
  if (!local) throw new Error("unresolved export " + symbol.name);
  return exportsValue(types, source, local, seen);
}

function bind(entries, types, runtime) {
  const names = new Map();
  for (const entry of entries) {
    const source = types.program.getSourceFile(entry.types);
    const values = [];
    entry.exports = types.exportsOf(entry.types).map((symbol) => {
      const name = symbol.name;
      const declaration = types.resolveAlias(symbol, entry.types);
      if (name === "default" || !declaration.declarations) {
        throw new Error("unsupported export " + name + " in " + entry.key);
      }
      const roles = [];
      if (declaration.flags & ts.SymbolFlags.Type) roles.push("type");
      if (exportsValue(types, source, symbol)) {
        roles.push("value");
        values.push(name);
      }
      if (!roles.length) throw new Error("unsupported export " + name);
      if (!names.has(declaration)) names.set(declaration, { entry, name });
      return { name, declaration, role: roles.join("+") };
    });
    entry.runtime = runtime.exportsOf(entry.runtime).map((symbol) => {
      const declaration = runtime.resolveAlias(symbol, entry.runtime);
      if (!declaration.declarations) throw new Error("unresolved runtime export " + symbol.name);
      return symbol.name;
    });
    if (values.join(" ") !== entry.runtime.join(" ")) {
      const mismatch = "expected " + values.join(", ") + ", got " + entry.runtime.join(", ");
      throw new Error(entry.key + " runtime mismatch: " + mismatch);
    }
  }
  return names;
}

function topLevel(node) {
  return ts.isSourceFile(node.parent) ||
    (ts.isVariableDeclaration(node) && ts.isSourceFile(node.parent.parent.parent));
}

function hidePrivate(node) {
  if (!ts.isClassDeclaration(node)) return node;
  const members = node.members.filter((item) => ts.isConstructorDeclaration(item) ||
    !(item.name && ts.isPrivateIdentifier(item.name)) &&
    !item.modifiers?.some((modifier) => modifier.kind === ts.SyntaxKind.PrivateKeyword));
  if (members.length !== node.members.length) {
    members.push(ts.factory.createPropertyDeclaration(
      [ts.factory.createModifier(ts.SyntaxKind.PrivateKeyword)], "__brand", undefined, undefined, undefined,
    ));
  }
  return ts.factory.updateClassDeclaration(node, node.modifiers, node.name, node.typeParameters, node.heritageClauses,
    members);
}

function render(entry, types, names, reached) {
  const { checker, program } = types;
  const groups = new Map();
  const queue = new Map();
  const helpers = new Map();
  const taken = new Set(entry.exports.map((item) => item.name));
  for (const key of names.values()) if (key.entry === entry) taken.add(key.name);
  let counter = 0;
  function helperName(symbol) {
    let name;
    do name = symbol.name + "$" + ++counter; while (taken.has(name));
    return name;
  }
  function refer(symbol) {
    if (!queue.has(symbol)) queue.set(symbol, symbol.declarations);
    const key = names.get(symbol);
    if (key) return key.entry === entry ? key.name : key.entry.name + "." + key.name;
    if (!helpers.has(symbol)) helpers.set(symbol, helperName(symbol));
    return helpers.get(symbol);
  }
  function mark(file) {
    const entries = reached.get(file);
    if (!entries || entries.has(entry.key)) return;
    entries.add(entry.key);
    for (const statement of program.getSourceFile(file).statements) {
      if (ts.isExportDeclaration(statement) && statement.moduleSpecifier) {
        mark(checker.getSymbolAtLocation(statement.moduleSpecifier).valueDeclaration.fileName);
      }
    }
  }
  function transform(context) {
    function visit(node) {
      if (ts.isImportTypeNode(node)) throw new Error("unsupported inline import type");
      if (ts.isIdentifier(node)) {
        const symbol = types.resolveAlias(checker.getSymbolAtLocation(node), entry.types);
        const decl = symbol?.declarations?.[0];
        if (decl && reached.has(decl.getSourceFile().fileName) && topLevel(decl)) {
          return ts.factory.createIdentifier(refer(symbol));
        }
      }
      return ts.visitEachChild(node, visit, context);
    }
    return visit;
  }
  function declaration(node) {
    mark(node.getSourceFile().fileName);
    let root = hidePrivate(node);
    if (ts.isVariableDeclaration(node)) {
      const statement = node.parent.parent;
      const list = ts.factory.updateVariableDeclarationList(node.parent, [node]);
      root = ts.factory.updateVariableStatement(statement, statement.modifiers, list);
    }
    const result = ts.transform(root, [transform]);
    try {
      return printer.printNode(ts.EmitHint.Unspecified, result.transformed[0], node.getSourceFile());
    } finally {
      result.dispose();
    }
  }
  mark(entry.types);
  const lines = [entry.key, ["runtime", ...entry.runtime].join(" ")];
  for (const item of entry.exports) {
    const name = refer(item.declaration);
    lines.push(item.role + " " + item.name + (item.name === name ? "" : " = " + name));
  }
  for (const [symbol, nodes] of queue) {
    groups.set(refer(symbol), nodes.map(declaration).join("\n"));
  }
  for (const name of [...groups.keys()].sort()) lines.push("", groups.get(name));
  return lines.join("\n") + "\n";
}

export function listingsFrom(fs, { workspace = false } = {}) {
  check(settings.errors);
  const { files, entries, inventory } = readPackage(fs, workspace);
  const types = graph(fs, files, false);
  const names = bind(entries, types, graph(fs, files, true));
  const reached = new Map(types.names.sort().map((name) => [name, new Set()]));
  const output = new Map();
  for (const entry of entries) output.set(entry.name + ".txt", render(entry, types, names, reached));
  for (const [file, keys] of reached) {
    inventory.push(file.slice(PACKAGE_ROOT.length + 1) + " " + ([...keys].join(" ") || "internal"));
  }
  output.set("files.txt", inventory.join("\n") + "\n");
  return output;
}

export function listings(root, workspace) {
  const mounts = { [PACKAGE_ROOT]: resolve(root), [LIB_ROOT]: LIB_DIR };
  if (workspace) mounts[WORKSPACE_ROOT] = resolve(workspace);
  return listingsFrom(nativeFs(mounts), { workspace: Boolean(workspace) });
}
