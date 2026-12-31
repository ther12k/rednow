import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { registerHooks, stripTypeScriptTypes } from 'node:module';
import { after, test } from 'node:test';
import { setTimeout as delay } from 'node:timers/promises';
import { Window } from 'happy-dom';
import { compile, compileModule } from 'svelte/compiler';
import { emit } from '@tauri-apps/api/event';
import { clearMocks, mockIPC } from '@tauri-apps/api/mocks';

const src = new URL('../src/', import.meta.url).href;
const hooks = registerHooks({
  resolve(specifier, context, next) {
    if (specifier === 'svelte') {
      return next(specifier, { ...context, conditions: [...context.conditions, 'browser'] });
    }
    if (context.parentURL?.startsWith(src) && ['@xterm/xterm', '@xterm/addon-fit'].includes(specifier)) {
      // Node cannot infer named exports from these UMD bundles as Vite does.
      const { url } = next(specifier, context);
      const name = specifier === '@xterm/xterm' ? 'Terminal' : 'FitAddon';
      const source = `import pkg from ${JSON.stringify(url)}; export const { ${name} } = pkg;`;
      return { url: `data:text/javascript,${encodeURIComponent(source)}`, shortCircuit: true };
    }
    try {
      return next(specifier, context);
    } catch (error) {
      if (error.code !== 'ERR_MODULE_NOT_FOUND' || !specifier.startsWith('.') ||
          !context.parentURL?.startsWith(src)) throw error;
      return next(`${specifier}.ts`, context);
    }
  },
  load(url, context, next) {
    if (url.startsWith(src) && url.endsWith('.svelte')) {
      const { js } = compile(readFileSync(new URL(url), 'utf8'), { filename: url });
      return { format: 'module', source: js.code, shortCircuit: true };
    }
    if (url.startsWith(src) && url.endsWith('.svelte.ts')) {
      const source = stripTypeScriptTypes(readFileSync(new URL(url), 'utf8'));
      const { js } = compileModule(source, { filename: url });
      return { format: 'module', source: js.code, shortCircuit: true };
    }
    return next(url, context);
  },
});

const window = new Window({ settings: { disableIframePageLoading: true } });
Object.assign(globalThis, { window, self: window, document: window.document });
for (const key of ['Node', 'Element', 'HTMLElement', 'Text', 'Comment', 'ResizeObserver']) {
  globalThis[key] = window[key];
}

const { mount, unmount, flushSync } = await import('svelte');
const { default: xterm } = await import('@xterm/xterm');
const { default: TerminalPanel } = await import('../src/components/Terminal.svelte');
const { default: PreviewPanel } = await import('../src/components/PreviewPanel.svelte');

after(async () => {
  hooks.deregister();
  await window.close();
});

function deferred() {
  let resolve;
  const promise = new Promise((done) => { resolve = done; });
  return { promise, resolve };
}

async function waitFor(predicate) {
  const deadline = Date.now() + 2000;
  while (!predicate()) {
    assert.ok(Date.now() < deadline, 'timed out waiting for component state');
    await delay(5);
  }
}

function mountPanel(t, component, props, commands) {
  mockIPC((command, args) => {
    assert.ok(Object.hasOwn(commands, command), `unexpected command: ${command}`);
    return commands[command](args);
  }, { shouldMockEvents: true });
  const target = document.createElement('div');
  document.body.append(target);
  const instance = mount(component, { target, props });
  t.after(async () => {
    await unmount(instance);
    target.remove();
    clearMocks();
  });
  return target;
}

const cwd = '/workspace';
const id = `pty:${JSON.stringify([cwd, 'term-1'])}`;
const generation = 42;
const snapshot = (sequence, output_chunks, first_sequence = 1) =>
  ({ id, cwd, generation, first_sequence, sequence, output_chunks });
const emitOutput = (sequence, data) => emit('pty:output', { id, generation, sequence, data });

function mountTerminal(t, getSnapshot) {
  let term;
  // The panel runs with xterm's real parser, write queue and onData replies;
  // only its canvas/DOM renderer is omitted in the Node test.
  t.mock.method(xterm.Terminal.prototype, 'open', function () { term = this; });
  const sent = [];
  const ready = deferred();
  mountPanel(t, TerminalPanel, { cwd }, {
    get_pty_snapshot: getSnapshot,
    pty_spawn: () => generation,
    pty_write: ({ id: target, data, generation: current }) => sent.push([target, data, current]),
    pty_resize: ready.resolve,
  });
  return {
    sent,
    ready: ready.promise,
    flush: () => new Promise((resolve) => term.write('', resolve)),
    line: () => term.buffer.active.getLine(0).translateToString(true),
  };
}

test('Terminal reattaches to history without sending historical replies', async (t) => {
  const terminal = mountTerminal(t, () => snapshot(1, ['history\x1b[6n']));
  await terminal.ready;
  await terminal.flush();
  assert.deepEqual(terminal.sent, []);
  assert.equal(terminal.line(), 'history');
});

test('Terminal answers a live query overlapping a reattachment snapshot exactly once', async (t) => {
  const requested = deferred();
  const initial = deferred();
  const terminal = mountTerminal(t, () => {
    requested.resolve();
    return initial.promise;
  });
  await requested.promise;
  await emitOutput(2, '!\x1b[6n');
  initial.resolve(snapshot(2, ['history\x1b[5n', '!\x1b[6n']));
  await terminal.ready;
  await terminal.flush();
  assert.deepEqual(terminal.sent, [[id, '\x1b[1;9R', generation]]);
  assert.equal(terminal.line(), 'history!');

  await emitOutput(2, '!\x1b[6n');
  await emitOutput(3, '\x1b[5n');
  await terminal.flush();
  assert.deepEqual(terminal.sent, [
    [id, '\x1b[1;9R', generation],
    [id, '\x1b[0n', generation],
  ]);
});

test('Terminal preserves the live boundary with reordered events and a snapshot gap', async (t) => {
  const requested = deferred();
  const initial = deferred();
  const terminal = mountTerminal(t, () => {
    requested.resolve();
    return initial.promise;
  });
  await requested.promise;
  await emitOutput(13, '?');
  await emitOutput(11, '!\x1b[');
  initial.resolve(snapshot(13, ['history\x1b[5n', '!\x1b[', '6n', '?'], 10));
  await terminal.ready;
  await terminal.flush();
  assert.deepEqual(terminal.sent, [[id, '\x1b[1;9R', generation]]);
  assert.equal(terminal.line(), 'history!?');
});

test('Terminal answers a fresh shell query captured before its initial snapshot', async (t) => {
  const requested = deferred();
  const initial = deferred();
  let count = 0;
  const terminal = mountTerminal(t, () => {
    if (count++ === 0) return null;
    requested.resolve();
    return initial.promise;
  });
  await requested.promise;
  await emitOutput(1, 'boot\x1b[6n');
  initial.resolve(snapshot(1, ['boot\x1b[6n']));
  await terminal.ready;
  await terminal.flush();
  assert.deepEqual(terminal.sent, [[id, '\x1b[1;5R', generation]]);
  assert.equal(terminal.line(), 'boot');
});

test('Terminal answers a fresh shell query delivered after its initial snapshot', async (t) => {
  let count = 0;
  const terminal = mountTerminal(t, () => count++ === 0 ? null : snapshot(0, []));
  await terminal.ready;
  await emitOutput(1, '\x1b[5n');
  await terminal.flush();
  assert.deepEqual(terminal.sent, [[id, '\x1b[0n', generation]]);
});

test('Terminal answers a live query spanning a recovered gap exactly once', async (t) => {
  const requested = deferred();
  const recovered = deferred();
  const terminal = mountTerminal(t, ({ afterSequence }) => {
    if (afterSequence === undefined) return snapshot(0, []);
    requested.resolve(afterSequence);
    return recovered.promise;
  });
  await terminal.ready;
  await emitOutput(1, 'already\x1b[5n');
  await emitOutput(2, '\x1b[');
  await emitOutput(4, '!');
  assert.equal(await requested.promise, 2);
  await emitOutput(5, '\x1b[5n');
  recovered.resolve(snapshot(4, ['6n', '!'], 3));
  await waitFor(() => terminal.sent.length >= 3);
  await emitOutput(3, '6n');
  await terminal.flush();
  assert.deepEqual(terminal.sent, [
    [id, '\x1b[0n', generation],
    [id, '\x1b[1;8R', generation],
    [id, '\x1b[0n', generation],
  ]);
  assert.equal(terminal.line(), 'already!');
});

test('Preview withdraws a lost endpoint and follows only the verified replacement', async (t) => {
  const server = { id: 'dev', generation, command: 'npm run dev' };
  const firstUrl = 'http://127.0.0.1:5100/';
  const nextUrl = 'http://127.0.0.1:5200/';
  const serverSnapshot = (phase, url) => ({ workspace_path: cwd, servers: [{ ...server, phase, url }] });
  const status = (phase) => emit('devserver:status', { ...server, workspace_path: cwd, phase });
  let response = serverSnapshot('ready', firstUrl);
  const opened = [];
  const pane = mountPanel(t, PreviewPanel, {
    workspacePath: cwd,
    requestedServer: { id: server.id, generation },
    onReviewBrief: () => {},
  }, {
    get_dev_server_snapshot: () => response,
    list_files: () => [],
    watch_git_status: () => {},
    unwatch_git_status: () => {},
    open_external_url: ({ url }) => opened.push(url),
  });
  flushSync();
  const input = pane.querySelector('.url-input');
  const open = pane.querySelector('[title="Open in system browser"]');
  const select = () => pane.querySelector('[title="Preview a ready server"]');
  await waitFor(() => input.value === firstUrl);
  assert.ok(select());
  open.click();

  const unverified = deferred();
  response = unverified.promise;
  await status('unverified');
  flushSync();
  assert.equal(input.value, '');
  assert.equal(open.disabled, true);
  assert.equal(select(), null);
  unverified.resolve(serverSnapshot('unverified', null));

  response = serverSnapshot('ready', nextUrl);
  await status('ready');
  await waitFor(() => input.value === nextUrl);
  assert.ok(select());
  open.click();
  assert.deepEqual(opened, [firstUrl, nextUrl]);
});
