import assert from 'node:assert/strict';
import test from 'node:test';
import xterm from '@xterm/xterm';
import { agentProviderNotice } from '../src/lib/agentProvider.ts';
import { replayTerminalSnapshot } from '../src/lib/terminalReplay.ts';

test('terminal reconnect and gap resync render history without replying to historical queries', async (t) => {
  const term = new xterm.Terminal();
  t.after(() => term.dispose());
  const sent = [];
  term.onData((data) => sent.push(data));
  const flush = () => new Promise((resolve) => term.write('', resolve));

  replayTerminalSnapshot(term, 'history\x1b[6n');
  await flush();
  assert.deepEqual(sent, []);
  assert.equal(term.buffer.active.getLine(0).translateToString(true), 'history');

  // These live writes bracket an asynchronous resync, one already queued
  // and one arriving immediately afterward. Both should still get replies.
  term.write('\x1b[5n');
  replayTerminalSnapshot(term, 'restored\x1b[6n\x1b[c');
  term.write('!\x1b[6n');
  await flush();
  assert.deepEqual(sent, ['\x1b[0n', '\x1b[1;10R']);
  assert.equal(term.buffer.active.getLine(0).translateToString(true), 'restored!');

  term.input('a', true);
  assert.equal(sent.at(-1), 'a');
});

test('a restored agent run determines the notice regardless of the next-turn selection', () => {
  const claude = { provider: 'Claude Code' };
  const assistant = { provider: 'Rednow Assistant' };
  assert.match(agentProviderNotice(claude, assistant.provider), /Claude Code manages its own permissions/);
  assert.match(agentProviderNotice(assistant, claude.provider), /Simulation only/);
  assert.match(agentProviderNotice(null, assistant.provider), /Simulation only/);
  assert.match(agentProviderNotice(null, claude.provider), /Claude Code manages its own permissions/);
  assert.equal(agentProviderNotice({ provider: 'Unknown' }, assistant.provider), null);
});
