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
for (const key of ['Node', 'Element', 'HTMLElement', 'Text', 'Comment', 'MutationObserver', 'ResizeObserver']) {
  globalThis[key] = window[key];
}

const { mount, unmount, flushSync } = await import('svelte');
const { default: xterm } = await import('@xterm/xterm');
const { default: TerminalPanel } = await import('../src/components/Terminal.svelte');
const { default: PreviewPanel } = await import('../src/components/PreviewPanel.svelte');
const { default: BleedPanel } = await import('../src/components/BleedPanel.svelte');
const { default: AgentStudio } = await import('../src/components/AgentStudio.svelte');
const { bleedEnabled } = await import('../src/lib/bleed.ts');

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

function mountPanel(t, component, props, commands, gateListen) {
  mockIPC((command, args) => {
    assert.ok(Object.hasOwn(commands, command), `unexpected command: ${command}`);
    return commands[command](args);
  }, { shouldMockEvents: true });
  if (gateListen) {
    const invoke = window.__TAURI_INTERNALS__.invoke;
    window.__TAURI_INTERNALS__.invoke = (command, args, options) =>
      command === 'plugin:event|listen'
        ? gateListen(args.event, () => invoke(command, args, options))
        : invoke(command, args, options);
  }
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

test('Bleed is hidden when the native host reports the default-off status', async (t) => {
  const calls = [];
  Object.defineProperty(globalThis, 'isTauri', { value: true, configurable: true });
  mockIPC((command, args) => {
    calls.push([command, args]);
    return { kind: 'status', data: { enabled: false } };
  });
  t.after(() => { delete globalThis.isTauri; clearMocks(); });
  assert.equal(await bleedEnabled(), false);
  assert.deepEqual(calls, [['plugin:bleed|request', { request: { op: 'status' } }]]);
});

test('Bleed panel reviews edit and import separately, reopens, and preserves scratch on conflict and undo', async (t) => {
  const calls = [];
  const scratch = { text: '<!-- original -->', base: { hash: 'original', revision: 0 } };
  const concurrent = { text: '<!-- concurrent edit -->', base: { hash: 'concurrent', revision: 1 } };
  const snapshot = (design, buffer = scratch) => ({ kind: 'snapshot', data: { design, scratch: buffer } });
  const initial = {
    revision: 1, fill: '#126C7A', can_undo: false,
    inspection: { png: 'data:image/png;base64,AA==', digest: 'initial' },
  };
  const edited = { ...initial, revision: 2, fill: '#E78536', inspection: null, can_undo: true };
  const dst = mountPanel(t, BleedPanel, {}, {
    'plugin:bleed|request': ({ request }) => {
      calls.push(request);
      switch (request.op) {
        case 'snapshot': return snapshot(null);
        case 'inspect': return snapshot(initial);
        case 'prepare_edit': return { kind: 'edit', data: { review: 1, before: initial.fill, after: edited.fill } };
        case 'apply_edit': return snapshot(edited);
        case 'reopen': return snapshot({ ...edited, inspection: initial.inspection });
        case 'review_import': return { kind: 'import', data: { review: 2, before: scratch, after: '<svg />' } };
        case 'apply_import': return Promise.reject('Scratch changed after review. Refresh and review again.');
        case 'undo': return snapshot({ ...initial, revision: 3, inspection: null }, concurrent);
        default: assert.fail(`Unexpected request ${request.op}`);
      }
    },
  });
  const button = (text) => [...dst.querySelectorAll('button')].find((b) => b.textContent.trim() === text);
  async function click(text) {
    await waitFor(() => button(text) && !button(text).disabled);
    flushSync(() => button(text).click());
    await waitFor(() => !dst.querySelector('[role=status]')?.textContent.includes('Working'));
  }
  await waitFor(() => dst.querySelector('textarea'));
  await click('Inspect synthetic card');
  assert.ok(dst.querySelector('img'));
  await click('Preview edit');
  assert.equal(calls.at(-1).op, 'prepare_edit');
  await click('Approve edit');
  assert.deepEqual(calls.at(-1), { op: 'apply_edit', review: 1 });
  assert.equal(button('Review import'), undefined);
  await click('Reopen edit');
  await click('Review import');
  assert.equal(dst.querySelector('pre.before').textContent, scratch.text);
  assert.equal(dst.querySelector('pre.after').textContent, '<svg />');
  await click('Approve import');
  assert.deepEqual(calls.at(-1), { op: 'apply_import', review: 2 });
  assert.match(dst.querySelector('[role=alert]').textContent, /Scratch changed/);
  assert.equal(dst.querySelector('textarea').value, scratch.text);
  await click('Undo design edit');
  assert.equal(dst.querySelector('textarea').value, concurrent.text);
});

test('Agent Studio can stop an approval run from a removed workspace after remount', async (t) => {
  const workspace = '/open-project';
  const removed = '/removed-worktree';
  let active = {
    run_id: 'worktree-run', conversation_id: 'worktree-chat', workspace: removed,
    provider: 'Rednow Assistant', status: 'running', cancel_requested: false,
    agent_message_id: 'simulated-message', content: '', output_start: 0, output_end: 0,
    persistence_error: false, plan_steps: [],
    pending_approval: { run_id: 'worktree-run', request_id: 'approval', workspace: removed },
  };
  const stopped = [];
  const stop = deferred();
  const pane = mountPanel(t, AgentStudio, { workspacePath: workspace }, {
    detect_agent_providers: () => [],
    list_agent_models: () => [],
    db_get_setting: () => null,
    db_list_conversations: (args) => {
      assert.deepEqual(args, { workspace });
      return [{ id: 'open-chat', workspace, title: 'Current chat', provider: 'Rednow Assistant' }];
    },
    db_get_messages: () => ({ messages: [], before: null }),
    agent_get_runtime_state: () => ({ active, unsaved: [] }),
    agent_cancel: ({ runId }) => {
      stopped.push(runId);
      return stop.promise.then(() => { active = null; });
    },
  });
  const stopButton = () => pane.querySelector('.run-elsewhere button');
  await waitFor(() => pane.querySelector('.run-elsewhere')?.textContent.includes('another workspace'));
  assert.equal(pane.querySelector('.approval-card'), null);
  assert.equal(pane.querySelector('textarea').disabled, true);
  assert.equal(stopButton()?.textContent.trim(), 'Stop run');
  flushSync(() => stopButton().click());
  assert.equal(stopButton().disabled, true);
  assert.deepEqual(stopped, ['worktree-run']);
  stop.resolve();
  await waitFor(() => !pane.querySelector('textarea').disabled);
  assert.equal(stopButton(), null);
});

const cwd = '/workspace';
const id = `pty:${JSON.stringify([cwd, 'term-1'])}`;
const generation = 42;
const snapshot = (sequence, output_chunks, first_sequence = 1) =>
  ({ id, cwd, generation, first_sequence, sequence, output_chunks, exit_code: null });
const completedSnapshot = (sequence, chunks, exit_code, first = 1) =>
  ({ ...snapshot(sequence, chunks, first), exit_code });
const emitOutput = (sequence, data, current = generation) =>
  emit('pty:output', { id, generation: current, sequence, data });
const emitExit = (sequence, exit_code, current = generation) =>
  emit('pty:exit', { id, generation: current, sequence, exit_code });

function mountTerminal(t, getSnapshot, { history = 0, getCursor, spawn, gateListen } = {}) {
  let term;
  // The panel runs with xterm's real parser, write queue and onData replies;
  // only its canvas/DOM renderer is omitted in the Node test.
  t.mock.method(xterm.Terminal.prototype, 'open', function () { term = this; });
  const sent = [];
  const ready = deferred();
  const target = mountPanel(t, TerminalPanel, { cwd }, {
    get_pty_output_cursor: getCursor ?? (() => ({ generation, sequence: history })),
    get_pty_snapshot: getSnapshot,
    pty_spawn: spawn ?? (() => generation),
    pty_write: ({ id: target, data, generation: current }) => sent.push([target, data, current]),
    pty_resize: ready.resolve,
  }, gateListen);
  const line = (index = 0) => term.buffer.active.getLine(index).translateToString(true);
  return {
    sent,
    ready: ready.promise,
    flush: () => new Promise((resolve) => term.write('', resolve)),
    line,
    text: () => Array.from({ length: term.buffer.active.length }, (_, index) => line(index)).join('\n').trimEnd(),
    status: () => { flushSync(); return target.querySelector('.terminal-status').textContent; },
    restart: () => { flushSync(); target.querySelector('button').click(); },
  };
}

test('Terminal reattaches to history without sending historical replies', async (t) => {
  const terminal = mountTerminal(t, () => snapshot(1, ['history\x1b[6n']), { history: 1 });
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
  }, { history: 1 });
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
  }, { history: 10 });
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

function permutations(items) {
  if (!items.length) return [[]];
  return items.flatMap((item, index) => permutations(items.filter((_, other) => other !== index))
    .map((rest) => [item, ...rest]));
}

test('Terminal reply matrix: every delivery order for snapshot and three overlapping events', async (t) => {
  const chunks = ['history\x1b[5n', '!\x1b[', '6n?'];
  for (const order of permutations(['snapshot', 1, 2, 3])) {
    await t.test(order.join(' -> '), async (t) => {
      const requested = deferred();
      const initial = deferred();
      const terminal = mountTerminal(t, () => {
        requested.resolve();
        return initial.promise;
      }, { history: 1 });
      await requested.promise;
      for (const action of order) {
        if (action === 'snapshot') {
          initial.resolve(snapshot(3, chunks));
          await terminal.ready;
          await terminal.flush();
        } else {
          // Send duplicates both before and after the snapshot wins.
          await emitOutput(action, chunks[action - 1]);
          await emitOutput(action, chunks[action - 1]);
        }
      }
      await terminal.flush();
      assert.deepEqual(terminal.sent, [[id, '\x1b[1;9R', generation]]);
      assert.equal(terminal.line(), 'history!?');
    });
  }
});

test('Terminal reply matrix: output during each listener registration', async (t) => {
  for (const listener of ['pty:output', 'pty:exit', 'pty:write-error']) {
    for (const timing of ['before installation', 'before acknowledgement']) {
      for (const captured of [true, false]) {
        // If the event cannot be delivered, the snapshot is its only source.
        if (!captured && listener === 'pty:output' && timing === 'before installation') continue;
        await t.test(`${listener} ${timing}, ${captured ? 'snapshot overlap' : 'event only'}`, async (t) => {
          const entered = deferred();
          const resume = deferred();
          const chunks = ['history\x1b[5n', '!\x1b[6n'];
          const terminal = mountTerminal(t, () => captured ? snapshot(2, chunks) : snapshot(1, chunks.slice(0, 1)), {
            history: 1,
            gateListen: async (event, register) => {
              if (event !== listener) return register();
              const handler = timing === 'before acknowledgement' ? await register() : null;
              entered.resolve();
              await resume.promise;
              return handler ?? register();
            },
          });
          await entered.promise;
          await emitOutput(2, chunks[1]);
          resume.resolve();
          await terminal.ready;
          await terminal.flush();
          assert.deepEqual(terminal.sent, [[id, '\x1b[1;9R', generation]]);
          assert.equal(terminal.line(), 'history!');
        });
      }
    }
  }
});

test('Terminal queue overflow does not move the cursor or mute a live query', async (t) => {
  const requested = deferred();
  const initial = deferred();
  const chunks = ['history\x1b[5n', '!\x1b[6n', ...Array(258).fill('x')];
  const terminal = mountTerminal(t, ({ afterSequence }) => {
    if (afterSequence === undefined) {
      requested.resolve();
      return initial.promise;
    }
    assert.equal(afterSequence, chunks.length);
    return snapshot(chunks.length, [], chunks.length + 1);
  }, { history: 1 });
  await requested.promise;
  for (let i = 1; i < chunks.length; i++) await emitOutput(i + 1, chunks[i]);
  initial.resolve(snapshot(chunks.length, chunks));
  await terminal.ready;
  await terminal.flush();
  assert.deepEqual(terminal.sent, [[id, '\x1b[1;9R', generation]]);
  assert.equal(terminal.text().replaceAll('\n', ''), `history!${'x'.repeat(258)}`);
});

test('Terminal merges available events when an initial snapshot is truncated', async (t) => {
  const requested = deferred();
  const initial = deferred();
  const terminal = mountTerminal(t, () => {
    requested.resolve();
    return initial.promise;
  }, { history: 1 });
  await requested.promise;
  // Sequence 3 was evicted by the backend and did not reach the listener.
  await emitOutput(2, 'retained\x1b[6n\x1b[');
  await emitOutput(4, '6n!');
  initial.resolve(snapshot(4, ['6n!'], 4));
  await terminal.ready;
  await emitOutput(2, 'retained\x1b[6n\x1b[');
  await terminal.flush();
  assert.deepEqual(terminal.sent, [[id, '\x1b[1;9R', generation]]);
  assert.equal(terminal.line(), 'retained6n!');
});

test('Terminal preserves a query split across the history/live boundary', async (t) => {
  const terminal = mountTerminal(t, () =>
    snapshot(11, ['history\x1b[5n\x1b[', '6n!'], 10), { history: 10 });
  await terminal.ready;
  await terminal.flush();
  assert.deepEqual(terminal.sent, [[id, '\x1b[1;8R', generation]]);
  assert.equal(terminal.line(), 'history!');
});

test('Terminal puts a reordered exit after the last output, without duplicating the tail', async (t) => {
  const terminal = mountTerminal(t, () => snapshot(2, ['history\x1b[5n', '!\x1b[6n']), { history: 1 });
  await terminal.ready;
  await terminal.flush();
  await emitExit(4, 7);
  await emitOutput(4, 'tail');
  assert.equal(terminal.status(), 'stopping');
  await emitOutput(3, ' ');
  await emitOutput(4, 'tail');
  await emitExit(4, 7);
  await terminal.flush();
  assert.equal(terminal.status(), 'exited');
  assert.deepEqual(terminal.sent, [[id, '\x1b[1;9R', generation]]);
  assert.match(terminal.text(), /^history! tail\n+\[Shell exited \(code 7\)/);
  assert.equal(terminal.text().match(/\[Shell exited/g).length, 1);
});

test('Terminal exit matrix: final output survives each listener registration timing', async (t) => {
  for (const listener of ['pty:output', 'pty:exit', 'pty:write-error']) {
    for (const timing of ['before installation', 'before acknowledgement']) {
      await t.test(`${listener} ${timing}`, async (t) => {
        const entered = deferred();
        const resume = deferred();
        const chunks = ['history\x1b[5n', ' tail\x1b[6n'];
        let completed = false;
        let spawns = 0;
        const terminal = mountTerminal(t, () => {
          assert.ok(completed, 'snapshot fetched after exit');
          return completedSnapshot(2, chunks, 7);
        }, {
          history: 1,
          spawn: () => { spawns++; return generation + 1; },
          gateListen: async (event, register) => {
            if (event !== listener) return register();
            const handler = timing === 'before acknowledgement' ? await register() : null;
            entered.resolve();
            await resume.promise;
            return handler ?? register();
          },
        });
        await entered.promise;
        completed = true;
        await emitOutput(2, chunks[1]);
        await emitExit(2, 7);
        resume.resolve();
        await waitFor(() => terminal.status() === 'exited' || terminal.status() === 'running');
        assert.equal(terminal.status(), 'exited');
        await emitOutput(2, chunks[1]);
        await emitExit(2, 7);
        await terminal.flush();
        assert.match(terminal.text(), /^history tail\n+\[Shell exited \(code 7\)/);
        assert.equal(terminal.text().match(/\[Shell exited/g).length, 1);
        assert.equal(spawns, 0);
        assert.deepEqual(terminal.sent, []);
      });
    }
  }
});

test('Terminal recovers a missing last chunk from the completed generation', async (t) => {
  const terminal = mountTerminal(t, ({ afterSequence }) => {
    if (afterSequence === undefined) return snapshot(1, ['history']);
    assert.equal(afterSequence, 1);
    return completedSnapshot(2, [' tail'], 0, 2);
  }, { history: 1 });
  await terminal.ready;
  await emitExit(2, 0);
  assert.equal(terminal.status(), 'stopping');
  await waitFor(() => terminal.status() === 'exited');
  await terminal.flush();
  assert.match(terminal.text(), /^history tail\n+\[Shell exited \(code 0\)/);
});

test('Terminal waits for in-flight gap recovery before showing the exit banner', async (t) => {
  const requested = deferred();
  const recovered = deferred();
  const terminal = mountTerminal(t, ({ afterSequence }) => {
    if (afterSequence === undefined) return snapshot(1, ['history']);
    requested.resolve(afterSequence);
    return recovered.promise;
  }, { history: 1 });
  await terminal.ready;
  await emitOutput(3, 'tail');
  assert.equal(await requested.promise, 1);
  await emitExit(3, 7);
  await delay(550);
  assert.equal(terminal.status(), 'stopping');
  recovered.resolve(completedSnapshot(3, [' ', 'tail'], 7, 2));
  await waitFor(() => terminal.status() === 'exited');
  await terminal.flush();
  assert.match(terminal.text(), /^history tail\n+\[Shell exited \(code 7\)/);
});

test('Terminal attaches when a concurrent shell starts and exits before automatic spawn', async (t) => {
  let attemptedSpawn = false;
  const terminal = mountTerminal(t, () => attemptedSpawn ? completedSnapshot(1, ['short-lived'], 0) : null, {
    spawn: ({ replaceGeneration }) => {
      assert.equal(replaceGeneration, undefined);
      assert.equal(attemptedSpawn, false);
      attemptedSpawn = true;
      throw new Error('PTY session changed');
    },
  });
  await waitFor(() => terminal.status() === 'exited');
  await terminal.flush();
  assert.match(terminal.text(), /^short-lived\n+\[Shell exited \(code 0\)/);
});

test('Terminal does not mistake a stale exit for a newly starting session', async (t) => {
  const requested = deferred();
  const initial = deferred();
  let spawned = 0;
  const terminal = mountTerminal(t, () => {
    if (spawned) return snapshot(1, ['new\x1b[6n']);
    requested.resolve();
    return initial.promise;
  }, {
    spawn: () => { spawned++; return generation; },
  });
  await requested.promise;
  await emitOutput(1, 'stale\x1b[6n', generation - 1);
  await emitExit(1, 9, generation - 1);
  initial.resolve(null);
  await terminal.ready;
  await terminal.flush();
  assert.equal(spawned, 1);
  assert.equal(terminal.status(), 'running');
  assert.deepEqual(terminal.sent, [[id, '\x1b[1;4R', generation]]);
  assert.equal(terminal.line(), 'new');
});

test('Terminal restart ignores old events and an in-flight snapshot from the previous attempt', async (t) => {
  let current = generation - 1;
  const requested = deferred();
  const previous = deferred();
  const terminal = mountTerminal(t, ({ afterSequence }) => {
    if (afterSequence !== undefined) {
      requested.resolve();
      return previous.promise;
    }
    return current === generation
      ? snapshot(1, ['new\x1b[6n'])
      : { ...snapshot(1, ['old']), generation: current };
  }, { getCursor: () => ({ generation: current, sequence: current === generation ? 0 : 1 }) });
  await terminal.ready;
  await emitOutput(3, 'unseen', current);
  await requested.promise;
  await emitExit(1, 7, current);
  assert.equal(terminal.status(), 'exited');

  current = generation;
  terminal.restart();
  await emitExit(3, 9, generation - 1);
  await emitOutput(4, 'stale\x1b[6n', generation - 1);
  await waitFor(() => terminal.status() === 'running');
  previous.resolve({ ...snapshot(3, ['oldReply\x1b[6n', 'unseen'], 2), generation: generation - 1 });
  await emitExit(4, 9, generation - 1);
  await terminal.flush();
  assert.equal(terminal.status(), 'running');
  assert.deepEqual(terminal.sent, [[id, '\x1b[1;4R', generation]]);
  assert.equal(terminal.line(), 'new');
});

test('Terminal restart cannot send a reply from an old xterm write to the new shell', async (t) => {
  let current = generation - 1;
  const terminal = mountTerminal(t, () => current === generation
    ? snapshot(1, ['new\x1b[6n'])
    : { ...snapshot(1, ['old']), generation: current }, {
    getCursor: () => ({ generation: current, sequence: current === generation ? 0 : 1 }),
  });
  await terminal.ready;
  await terminal.flush();
  await emitOutput(2, ' queued\x1b[5n', current);
  await emitExit(2, 7, current);
  current = generation;
  terminal.restart();
  await waitFor(() => terminal.status() === 'running');
  await terminal.flush();
  assert.deepEqual(terminal.sent, [[id, '\x1b[1;4R', generation]]);
  assert.equal(terminal.line(), 'new');
});

test('Terminal restart restores the cursor hidden by the exited shell', async (t) => {
  const oldGeneration = generation - 1;
  let current = oldGeneration;
  const terminal = mountTerminal(t, () => current === oldGeneration
    ? { ...snapshot(0, []), generation: oldGeneration }
    : snapshot(1, ['\x1b[?25$p']), {
    getCursor: () => ({ generation: current, sequence: 0 }),
  });
  await terminal.ready;
  await emitOutput(1, '\x1b[?25l\x1b[?25$p', oldGeneration);
  await terminal.flush();
  assert.deepEqual(terminal.sent, [[id, '\x1b[?25;2$y', oldGeneration]]);
  await emitExit(1, 0, oldGeneration);
  current = generation;
  terminal.restart();
  await waitFor(() => terminal.status() === 'running');
  await terminal.flush();
  assert.deepEqual(terminal.sent, [
    [id, '\x1b[?25;2$y', oldGeneration],
    [id, '\x1b[?25;1$y', generation],
  ]);
});

test('Terminal parser restart matrix: incomplete sequences do not affect a new shell', async (t) => {
  for (const prefix of ['\x1b]0;', '\x1b]2;title', '\x1b]8;;link', '\x1b[31', '\x1bPqdata', '\x1b_']) {
    for (const flush of [true, false]) {
      await t.test(`${JSON.stringify(prefix)}, ${flush ? 'flushed' : 'queued'}`, async (t) => {
        const oldGeneration = generation - 1;
        let current = oldGeneration;
        let completed = false;
        const terminal = mountTerminal(t, () => {
          if (current === generation) return snapshot(1, ['new$ ']);
          return completed
            ? { ...completedSnapshot(2, ['old', prefix], 7), generation: oldGeneration }
            : { ...snapshot(1, ['old']), generation: oldGeneration };
        }, {
          getCursor: () => ({ generation: current, sequence: completed ? 2 : 1 }),
          spawn: ({ replaceGeneration }) => {
            assert.ok(completed);
            assert.equal(replaceGeneration, oldGeneration);
            current = generation;
            return generation;
          },
        });
        await terminal.ready;
        await emitOutput(2, prefix, oldGeneration);
        if (flush) await terminal.flush();
        completed = true;
        await emitExit(2, 7, oldGeneration);
        assert.equal(terminal.status(), 'exited');

        terminal.restart();
        await waitFor(() => terminal.status() === 'running');
        await terminal.flush();
        const prompt = terminal.line();
        await emitOutput(2, 'live\x1b[6n');
        await terminal.flush();
        assert.deepEqual({ prompt, line: terminal.line(), replies: terminal.sent }, {
          prompt: 'new$ ',
          line: 'new$ live',
          replies: [[id, '\x1b[1;10R', generation]],
        });
      });
    }
  }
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
