import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { test } from 'node:test';
import { compile } from 'svelte/compiler';
import ts from 'typescript';

test('CaptureInspector client render has no undeclared identifiers', () => {
  const filename = fileURLToPath(new URL('../src/components/CaptureInspector.svelte', import.meta.url));
  const { js } = compile(readFileSync(filename, 'utf8'), { filename, generate: 'client' });
  const virtualFile = `${filename}.js`;
  const options = {
    allowJs: true,
    checkJs: true,
    noEmit: true,
    noResolve: true,
    types: [],
    target: ts.ScriptTarget.ESNext,
    module: ts.ModuleKind.ESNext,
  };
  const host = ts.createCompilerHost(options);
  const getSourceFile = host.getSourceFile.bind(host);
  host.getSourceFile = (path, ...args) =>
    path === virtualFile ? ts.createSourceFile(path, js.code, args[0], true) : getSourceFile(path, ...args);
  const program = ts.createProgram([virtualFile], options, host);

  // Check lexical names without depending on Svelte's internal module types.
  const undeclared = program.getSemanticDiagnostics(program.getSourceFile(virtualFile))
    .filter(({ code }) => [18004, 2304, 2552, 2580, 2591].includes(code))
    .map(({ messageText }) => ts.flattenDiagnosticMessageText(messageText, '\n'));
  assert.deepEqual(undeclared, []);
});
