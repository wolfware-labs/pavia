import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import ts from "typescript";
import { expect, test } from "vitest";

const root = resolve(import.meta.dirname, "..");
const readme = readFileSync(resolve(root, "README.md"), "utf8");
const entries = [
  {
    name: "@pavia/client",
    file: "index",
    fromPackage: () => import("@pavia/client"),
    fromSource: () => import("../src/index.js"),
  },
  {
    name: "@pavia/client/generated",
    file: "generated/index",
    fromPackage: () => import("@pavia/client/generated"),
    fromSource: () => import("../src/generated/index.js"),
  },
  {
    name: "@pavia/client/wire",
    file: "wire/index",
    fromPackage: () => import("@pavia/client/wire"),
    fromSource: () => import("../src/wire/index.js"),
  },
];

function inventory(name: string) {
  const section = readme.split("### `" + name + "`")[1]?.split("\n##")[0];
  if (!section) throw new Error(`Missing README section for ${name}`);
  return [...section.matchAll(/^- \*\*(Types|Values|Types and values)\*\* (.+)$/gm)].flatMap(([, kind, list]) => {
    if (!kind || !list) throw new Error(`Missing export list in README section for ${name}`);
    return [...list.matchAll(/`(\w+)`/g)].map(([, key]) => {
      if (!key) throw new Error(`Missing export name in README section for ${name}`);
      return { name: key, type: kind !== "Values", value: kind !== "Types" };
    });
  });
}

function declarations() {
  const config = ts.readConfigFile(resolve(root, "tsconfig.json"), ts.sys.readFile);
  const { options, fileNames } = ts.parseJsonConfigFileContent(config.config, ts.sys, root);
  const source = ts.createProgram(fileNames, { ...options, emitDeclarationOnly: true });
  const files = new Map<string, string>();
  source.emit(undefined, (file, text) => files.set(file, text));
  const host = ts.createCompilerHost(options);
  const directories = new Set([...files.keys()].map((file) => dirname(file)));
  const { fileExists, readFile, directoryExists } = host;
  if (!directoryExists) throw new Error(`Missing compiler host directory lookup for ${root}`);
  host.directoryExists = (dir) => directories.has(dir) || directoryExists(dir);
  host.fileExists = (file) => files.has(file) || fileExists(file);
  host.readFile = (file) => files.get(file) ?? readFile(file);
  return { program: ts.createProgram([...files.keys()], options, host), files };
}

const { program, files } = declarations();
const checker = program.getTypeChecker();

function target(symbol: ts.Symbol) {
  return symbol.flags & ts.SymbolFlags.Alias ? checker.getAliasedSymbol(symbol) : symbol;
}

function exportsOf(file: string) {
  const path = resolve(root, "dist", file + ".d.ts");
  const source = program.getSourceFile(path);
  if (!source) throw new Error(`Missing entry ${path}`);
  const symbol = checker.getSymbolAtLocation(source);
  if (!symbol) throw new Error(`Missing module symbol for ${path}`);
  return checker.getExportsOfModule(symbol);
}

test("each documented name belongs to one entry", () => {
  const names = entries.flatMap(({ name }) => inventory(name).map((item) => item.name));
  expect(new Set(names).size).toBe(names.length);
});

for (const { name, file, fromPackage, fromSource } of entries) {
  test(`${name} resolves to the workspace source`, async () => {
    expect(await fromPackage()).toBe(await fromSource());
  });

  test(`${name} exports the documented types and values`, async () => {
    const expected = inventory(name);
    const actual = exportsOf(file).map((symbol) => {
      const flags = target(symbol).flags;
      return {
        name: symbol.name,
        type: Boolean(flags & ts.SymbolFlags.Type),
        value: Boolean(flags & ts.SymbolFlags.Value),
      };
    });
    expect(actual).toEqual(expect.arrayContaining(expected));
    expect(actual).toHaveLength(expected.length);
    const values = expected.filter((item) => item.value).map((item) => item.name);
    expect(Object.keys(await fromSource()).sort()).toEqual(values.sort());
  });
}

function referencedName(node: ts.Node) {
  if (ts.isTypeReferenceNode(node)) return node.typeName;
  if (ts.isExpressionWithTypeArguments(node)) return node.expression;
  if (ts.isTypeQueryNode(node)) return node.exprName;
  if (ts.isImportTypeNode(node)) return node.qualifier;
}

const exposed = new Set(["index", "generated/index"].flatMap(exportsOf).map(target));

function visit(node: ts.Node) {
  const modifiers = ts.canHaveModifiers(node) ? ts.getModifiers(node) : undefined;
  if (modifiers?.some(({ kind }) =>
    kind === ts.SyntaxKind.PrivateKeyword || kind === ts.SyntaxKind.ProtectedKeyword
  )) return;
  if (ts.getJSDocTags(node).some((tag) => tag.tagName.text === "internal")) return;
  const reference = referencedName(node);
  if (reference) {
    const symbol = checker.getSymbolAtLocation(reference);
    if (!symbol) throw new Error(`Unresolved type ${reference.getText()}`);
    const resolved = target(symbol);
    const local = resolved.declarations?.some((decl) => files.has(decl.getSourceFile().fileName));
    if (local && !(resolved.flags & ts.SymbolFlags.TypeParameter)) {
      expect(exposed.has(resolved), `${node.getSourceFile().fileName} uses ${reference.getText()}`).toBe(true);
    }
  }
  ts.forEachChild(node, visit);
}

test("public app and generated declarations use only types available from those entries", () => {
  for (const symbol of exposed) symbol.declarations?.forEach(visit);
});

test("the public declaration check catches a method that uses a wire type", () => {
  const session = exportsOf("wire/index").find((symbol) => symbol.name === "ClientSession");
  if (!session) throw new Error("Missing ClientSession in the wire entry");
  const method = checker.getDeclaredTypeOfSymbol(target(session)).getProperty("handleInput")?.valueDeclaration;
  if (!method) throw new Error("Missing ClientSession.handleInput");
  expect(() => visit(method)).toThrow("session.d.ts uses SessionInput");
});
