import { filterReviewComments, reviewSettingKey } from './reviewBrief.mjs';

/** @import {ReviewComment} from './reviewBrief.mjs' */
/** @typedef {{revision: number, comments: unknown[]}} ReviewRecord */
/** @typedef {{kind: 'add', item: ReviewComment} | {kind: 'status', item: ReviewComment, status: ReviewComment['status']}} ReviewChange */
/** @typedef {{change: ReviewChange, state: 'saving' | 'failed' | 'conflict'}} PendingReview */
/** @typedef {(pending: PendingReview | null, saved?: {comments: ReviewComment[], change: ReviewChange}) => void} ReviewListener */

/** @param {ReviewComment} a @param {ReviewComment} b */
function sameAnchorAndText(a, b) {
  return a.workspace === b.workspace && a.capture === b.capture && a.origin === b.origin &&
    a.comment === b.comment && a.index === b.index &&
    a.viewport.w === b.viewport.w && a.viewport.h === b.viewport.h &&
    a.element.tag === b.element.tag && a.element.depth === b.element.depth &&
    a.box.x === b.box.x && a.box.y === b.box.y && a.box.w === b.box.w && a.box.h === b.box.h;
}

/** @param {ReviewComment[]} current @param {ReviewChange} change */
function applyChange(current, change) {
  const item = current.find(({ id }) => id === change.item.id);
  if (!item) return change.kind === 'add' ? [...current, change.item] : null;
  if (!sameAnchorAndText(item, change.item)) return null;
  // An earlier attempt may have committed even if its IPC response was lost.
  if (change.kind === 'add' || item.status === change.status) return current;
  return current.map((other) => other === item ? { ...item, status: change.status } : other);
}

/**
 * @param {{
 *   read: (key: string) => Promise<ReviewRecord>,
 *   compareAndSwap: (key: string, revision: number, comments: ReviewComment[]) => Promise<boolean>,
 * }} io
 */
export function createReviewPersistence(io) {
  /** @type {Map<string, PendingReview>} */
  const pending = new Map();
  /** @type {Map<string, Set<ReviewListener>>} */
  const listeners = new Map();

  /** @param {string} workspace @param {string} capture */
  async function load(workspace, capture) {
    const { revision, comments } = await io.read(reviewSettingKey(workspace, capture));
    const valid = filterReviewComments(comments, workspace, capture);
    if (valid.length !== comments.length) throw new Error('Invalid stored review comments');
    return { revision, comments: valid };
  }

  /** @param {string} key @param {{comments: ReviewComment[], change: ReviewChange}} [saved] */
  function notify(key, saved) {
    for (const listener of listeners.get(key) ?? []) listener(pending.get(key) ?? null, saved);
  }

  /** @param {string} workspace @param {string} capture @param {ReviewChange} change */
  async function attempt(workspace, capture, change) {
    const key = reviewSettingKey(workspace, capture);
    pending.set(key, { change, state: 'saving' });
    notify(key);
    /** @type {ReviewComment[] | undefined} */
    let saved;
    let state = /** @type {PendingReview['state']} */ ('conflict');
    try {
      // Rebase only this intent on the latest record, never the old full array.
      for (let attempt = 0; attempt < 3; attempt++) {
        const { comments, revision } = await load(workspace, capture);
        const next = applyChange(comments, change);
        if (!next) break;
        if (next === comments || await io.compareAndSwap(key, revision, next)) {
          saved = next;
          break;
        }
      }
    } catch {
      state = 'failed';
    }
    if (saved) {
      pending.delete(key);
      notify(key, { comments: saved, change });
    } else {
      pending.set(key, { change, state });
      notify(key);
    }
    return saved !== undefined;
  }

  return {
    load,
    /** @param {string} workspace @param {string} capture @param {ReviewListener} listener */
    subscribe(workspace, capture, listener) {
      const key = reviewSettingKey(workspace, capture);
      const scoped = listeners.get(key) ?? new Set();
      scoped.add(listener);
      listeners.set(key, scoped);
      listener(pending.get(key) ?? null);
      return () => {
        scoped.delete(listener);
        if (!scoped.size) listeners.delete(key);
      };
    },
    /** @param {string} workspace @param {string} capture @param {ReviewChange} change */
    async save(workspace, capture, change) {
      if (pending.has(reviewSettingKey(workspace, capture))) return false;
      return attempt(workspace, capture, change);
    },
    /** @param {string} workspace @param {string} capture */
    async retry(workspace, capture) {
      const failed = pending.get(reviewSettingKey(workspace, capture));
      if (!failed || failed.state === 'saving') return false;
      return attempt(workspace, capture, failed.change);
    },
    /** @param {string} workspace @param {string} capture */
    discard(workspace, capture) {
      const key = reviewSettingKey(workspace, capture);
      if (pending.get(key)?.state === 'saving') return;
      if (pending.delete(key)) notify(key);
    },
    hasPendingReviewSaves() {
      return [...pending.values()].some(({ state }) => state === 'saving');
    },
    failedChanges() {
      return [...pending.values()].filter(({ state }) => state !== 'saving').map(({ change }) => change);
    },
  };
}
