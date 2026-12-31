import test from 'node:test';
import assert from 'node:assert/strict';
import {
  parseReviewComments, reviewPageOrigin, reviewSettingKey, serializeReviewBrief,
} from '../src/lib/reviewBrief.mjs';
import { createReviewPersistence } from '../src/lib/reviewPersistence.mjs';

const workspace = '/work/a';
const capture = '1798689600000000000';
const comment = {
  id: 'c1', workspace, capture, origin: 'http://localhost:3000',
  viewport: { w: 390, h: 844 },
  element: { tag: 'button', depth: 2 }, index: 4,
  box: { x: 12, y: 20, w: 90, h: 40 }, comment: 'Increase contrast',
  status: 'open',
};

test('settings keys and stored reviews are isolated by workspace and capture', () => {
  assert.notEqual(reviewSettingKey(workspace, capture), reviewSettingKey('/work/b', capture));
  assert.notEqual(reviewSettingKey(workspace, capture), reviewSettingKey(workspace, '42'));
  assert.notEqual(reviewSettingKey('a:b', 'c'), reviewSettingKey('a', 'b:c'));
  const raw = JSON.stringify([comment]);
  assert.deepEqual(parseReviewComments(raw, workspace, capture), [comment]);
  assert.deepEqual(parseReviewComments(raw, '/work/b', capture), []);
  assert.deepEqual(parseReviewComments(raw, workspace, '42'), []);
});

test('invalid and duplicate records cannot break a loaded review', () => {
  for (const raw of [null, '{bad json', '{}']) {
    assert.deepEqual(parseReviewComments(raw, workspace, capture), []);
  }
  const raw = JSON.stringify([
    {}, { ...comment, index: -1 }, { ...comment, viewport: null },
    { ...comment, element: undefined }, { ...comment, box: { ...comment.box, x: '12' } },
    { ...comment, status: 'new' }, { ...comment, comment: ' ' }, comment, comment,
  ]);
  assert.deepEqual(parseReviewComments(raw, workspace, capture), [comment]);
});

test('brief exports only selected open comments with structured anchors and guidance', () => {
  const brief = serializeReviewBrief([
    comment,
    { ...comment, id: 'c2', comment: 'Already addressed', status: 'resolved' },
    { ...comment, id: 'c3', comment: 'Not selected' },
  ], new Set(['c1', 'c2']));
  assert.match(brief, /Reuse the project's existing design system, components, and tokens/);
  assert.match(brief, /empty, error, mobile, and interaction states/);
  assert.match(brief, new RegExp(`Capture: ${capture}`));
  assert.match(brief, /Page origin: http:\/\/localhost:3000/);
  assert.match(brief, /Viewport: 390 x 844 px/);
  assert.match(brief, /### 1\. button/);
  assert.match(brief, /Outline index \(zero-based\): 4/);
  assert.match(brief, /Depth: 2/);
  assert.match(brief, /Bounding box \(px\): x=12, y=20, w=90, h=40/);
  assert.match(brief, /Increase contrast/);
  assert.doesNotMatch(brief, /Already addressed|Not selected/);
  assert.equal(serializeReviewBrief([comment], new Set()), '');
});

test('resolved and reopened comments round-trip without changing their anchors', () => {
  const resolved = { ...comment, status: 'resolved' };
  const [saved] = parseReviewComments(JSON.stringify([resolved]), workspace, capture);
  assert.deepEqual(saved, resolved);
  const selected = new Set([comment.id]);
  assert.equal(serializeReviewBrief([saved], selected), '');
  assert.equal(
    serializeReviewBrief([{ ...saved, status: 'open' }], selected),
    serializeReviewBrief([comment], selected),
  );
});

test('brief omits raw capture fields, local workspace paths and credential-bearing URL parts', () => {
  const url = 'https://demo:password@example.test/private?token=secret#session';
  assert.equal(reviewPageOrigin(url), 'https://example.test');
  assert.equal(reviewPageOrigin('file:///work/a'), '');
  assert.equal(reviewPageOrigin('not a URL'), '');

  const brief = serializeReviewBrief([{
    ...comment,
    origin: url,
    title: 'raw page title',
    element: { ...comment.element, text: 'raw element text' },
    outline: [{ text: 'full outline' }],
  }], new Set([comment.id]));
  assert.match(brief, /Page origin: https:\/\/example\.test/);
  assert.doesNotMatch(brief, /demo|password|private|token=|secret|session|\/work\/a|raw page|raw element|full outline/);
});

test('multiline requests stay literal and mixed-scope reviews are not exported', () => {
  const brief = serializeReviewBrief([
    { ...comment, comment: 'First change\r\n\r\n# Also change this\n![test](https://example.test)' },
  ], new Set([comment.id]));
  assert.ok(brief.includes('    First change\n\n    # Also change this\n    ![test](https://example.test)'));
  for (const otherScope of [{ workspace: '/work/b' }, { capture: '42' }]) {
    assert.equal(serializeReviewBrief([comment, { ...comment, ...otherScope, id: 'c2' }], new Set(['c1', 'c2'])), '');
  }
});

function memoryReviewSettings(initial = []) {
  const key = reviewSettingKey(workspace, capture);
  const records = new Map([[key, { revision: 0, comments: initial }]]);
  const writes = [];
  return {
    key,
    writes,
    read: async (key) => structuredClone(records.get(key) ?? { revision: 0, comments: [] }),
    compareAndSwap: async (key, expected, comments) => {
      const current = records.get(key)?.revision ?? 0;
      writes.push({ expected, current });
      if (current !== expected) return false;
      records.set(key, { revision: current + 1, comments: structuredClone(comments) });
      return true;
    },
  };
}

test('failed draft survives unmount, appears on remount and can be retried in its own scope', async () => {
  const db = memoryReviewSettings();
  let rejectWrite;
  const blockedWrite = new Promise((_, reject) => { rejectWrite = reject; });
  let fail = true;
  const store = createReviewPersistence({
    read: db.read,
    compareAndSwap: (...args) => fail ? blockedWrite : db.compareAndSwap(...args),
  });
  const original = [];
  const unsubscribe = store.subscribe(workspace, capture, (state) => original.push(state?.state));
  const change = { kind: 'add', item: comment };
  const writing = store.save(workspace, capture, change);
  assert.equal(store.hasPendingReviewSaves(), true);
  assert.equal(await store.save(workspace, capture, { ...change, item: { ...comment, id: 'other' } }), false);
  unsubscribe();
  rejectWrite(new Error('disk full'));
  assert.equal(await writing, false);
  assert.equal(store.hasPendingReviewSaves(), false);
  assert.deepEqual(store.failedChanges(), [change]);
  assert.deepEqual(original, [undefined, 'saving']);
  for (const [otherWorkspace, otherCapture] of [[workspace, '42'], ['/work/b', capture]]) {
    const stop = store.subscribe(otherWorkspace, otherCapture, (state) => assert.equal(state, null));
    assert.equal(await store.retry(otherWorkspace, otherCapture), false);
    stop();
  }
  const remount = [];
  const stop = store.subscribe(workspace, capture, (state) => remount.push(state));
  assert.deepEqual(remount.at(-1), { change, state: 'failed' });
  fail = false;
  assert.equal(await store.retry(workspace, capture), true);
  assert.deepEqual(remount.map((state) => state?.state), ['failed', 'saving', undefined]);
  assert.deepEqual(await db.read(db.key), { revision: 1, comments: [comment] });
  assert.deepEqual(store.failedChanges(), []);
  stop();
});

test('two writers rebase stale revisions without overwriting remote additions or status changes', async () => {
  const db = memoryReviewSettings([comment]);
  const writerA = createReviewPersistence(db);
  const writerB = createReviewPersistence(db);
  const second = { ...comment, id: 'c2', comment: 'Increase spacing' };
  const third = { ...comment, id: 'c3', comment: 'Align label' };
  assert.deepEqual(await Promise.all([
    writerA.save(workspace, capture, { kind: 'add', item: second }),
    writerB.save(workspace, capture, { kind: 'add', item: third }),
  ]), [true, true]);
  assert.deepEqual(await Promise.all([
    writerA.save(workspace, capture, { kind: 'status', item: comment, status: 'resolved' }),
    writerB.save(workspace, capture, { kind: 'status', item: second, status: 'resolved' }),
  ]), [true, true]);
  assert.deepEqual(await db.read(db.key), {
    revision: 4,
    comments: [{ ...comment, status: 'resolved' }, { ...second, status: 'resolved' }, third],
  });
  assert.equal(db.writes.filter(({ expected, current }) => expected !== current).length, 2);
});

test('retry after a lost write response does not duplicate or reopen a saved draft', async () => {
  const db = memoryReviewSettings();
  const store = createReviewPersistence({
    read: db.read,
    compareAndSwap: async (...args) => {
      await db.compareAndSwap(...args);
      throw new Error('lost IPC response');
    },
  });
  assert.equal(await store.save(workspace, capture, { kind: 'add', item: comment }), false);
  const resolved = { ...comment, status: 'resolved' };
  assert.equal(await db.compareAndSwap(db.key, 1, [resolved]), true);
  assert.equal(await store.retry(workspace, capture), true);
  assert.deepEqual(await db.read(db.key), { revision: 2, comments: [resolved] });
});

test('a missing or replaced status target surfaces a conflict without writing', async () => {
  for (const current of [[], [{ ...comment, comment: 'A different request' }]]) {
    const db = memoryReviewSettings(current);
    const store = createReviewPersistence(db);
    const states = [];
    const stop = store.subscribe(workspace, capture, (state) => states.push(state));
    const change = { kind: 'status', item: comment, status: 'resolved' };
    assert.equal(await store.save(workspace, capture, change), false);
    assert.deepEqual(states.at(-1), { change, state: 'conflict' });
    assert.deepEqual(await db.read(db.key), { revision: 0, comments: current });
    assert.equal(db.writes.length, 0);
    store.discard(workspace, capture);
    assert.equal(states.at(-1), null);
    assert.deepEqual(store.failedChanges(), []);
    stop();
  }
});

test('repeated revision races retain the change for explicit retry', async () => {
  const db = memoryReviewSettings();
  let contested = true;
  let attempts = 0;
  const store = createReviewPersistence({
    read: db.read,
    compareAndSwap: async (...args) => {
      attempts++;
      return contested ? false : db.compareAndSwap(...args);
    },
  });
  const change = { kind: 'add', item: comment };
  assert.equal(await store.save(workspace, capture, change), false);
  assert.equal(attempts, 3);
  const remount = [];
  const stop = store.subscribe(workspace, capture, (state) => remount.push(state));
  assert.deepEqual(remount.at(-1), { state: 'conflict', change });
  contested = false;
  assert.equal(await store.retry(workspace, capture), true);
  assert.deepEqual(await db.read(db.key), { revision: 1, comments: [comment] });
  stop();
});
