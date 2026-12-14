import assert from 'node:assert/strict';
import test from 'node:test';
import { closeEditorTab } from '../src/lib/editorTabClose.js';

const clean = { path: '/workspace/clean.ts', name: 'clean.ts', content: 'saved', isDirty: false };
const dirty = { path: '/workspace/dirty.ts', name: 'dirty.ts', content: 'unsaved edit', isDirty: true };
const noPrompt = () => assert.fail('Unexpected discard prompt');

test('cancelling discard retains the tab, text and active selection', () => {
  const tabs = [clean, dirty];
  const activePath = dirty.path;
  const result = closeEditorTab(tabs, activePath, dirty.path, message => {
    assert.match(message, /dirty\.ts/);
    return false;
  });
  assert.equal(result, null);
  assert.deepEqual(tabs, [clean, dirty]);
  assert.equal(tabs[1].content, 'unsaved edit');
});

test('confirming discard closes the dirty tab and selects the last remaining tab', () => {
  const tabs = [clean, dirty];
  assert.deepEqual(closeEditorTab(tabs, dirty.path, dirty.path, () => true), {
    tabs: [clean],
    activePath: clean.path,
  });
  assert.equal(tabs.length, 2);
});

test('closing a clean background tab neither prompts nor changes the active tab', () => {
  assert.deepEqual(closeEditorTab([clean, dirty], dirty.path, clean.path, noPrompt), {
    tabs: [dirty],
    activePath: dirty.path,
  });
});

test('closing the final clean tab clears selection; an unknown tab is a no-op', () => {
  assert.deepEqual(closeEditorTab([clean], clean.path, clean.path, noPrompt), {
    tabs: [],
    activePath: null,
  });
  assert.equal(closeEditorTab([clean], clean.path, '/unknown', noPrompt), null);
});
