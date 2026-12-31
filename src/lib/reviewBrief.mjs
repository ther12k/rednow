/** @typedef {{w: number, h: number}} ReviewViewport */
/** @typedef {ReviewViewport & {x: number, y: number}} ReviewBox */
/**
 * @typedef {object} ReviewComment
 * @property {string} id
 * @property {string} workspace
 * @property {string} capture
 * @property {string} origin
 * @property {ReviewViewport} viewport
 * @property {{tag: string, depth: number}} element
 * @property {number} index
 * @property {ReviewBox} box
 * @property {string} comment
 * @property {'open' | 'resolved'} status
 */

/** @param {string} workspace @param {string} capture */
export function reviewSettingKey(workspace, capture) {
  return `review-comments:v1:${encodeURIComponent(workspace)}:${encodeURIComponent(capture)}`;
}

/** @param {string} url */
export function reviewPageOrigin(url) {
  try {
    const parsed = new URL(url);
    return ['http:', 'https:'].includes(parsed.protocol) ? parsed.origin : '';
  } catch {
    return '';
  }
}

/** @param {unknown} value @returns {value is Record<string, unknown>} */
function isRecord(value) {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

/** @param {unknown} value @returns {value is ReviewComment} */
function isReviewComment(value) {
  return isRecord(value) &&
    typeof value.id === 'string' && value.id.length > 0 &&
    typeof value.workspace === 'string' && typeof value.capture === 'string' &&
    typeof value.origin === 'string' &&
    isRecord(value.viewport) &&
    Number.isFinite(value.viewport.w) && Number.isFinite(value.viewport.h) &&
    isRecord(value.element) && typeof value.element.tag === 'string' &&
    Number.isFinite(value.element.depth) &&
    typeof value.index === 'number' && Number.isInteger(value.index) && value.index >= 0 &&
    isRecord(value.box) &&
    [value.box.x, value.box.y, value.box.w, value.box.h].every(Number.isFinite) &&
    typeof value.comment === 'string' && value.comment.trim().length > 0 &&
    (value.status === 'open' || value.status === 'resolved');
}

/** @param {string | null} raw @param {string} workspace @param {string} capture @returns {ReviewComment[]} */
export function parseReviewComments(raw, workspace, capture) {
  if (!raw) return [];
  try {
    /** @type {unknown} */
    const value = JSON.parse(raw);
    return Array.isArray(value) ? filterReviewComments(value, workspace, capture) : [];
  } catch {
    return [];
  }
}

/** @param {unknown[]} items @param {string} workspace @param {string} capture */
export function filterReviewComments(items, workspace, capture) {
  const ids = new Set();
  return items.filter(/** @returns {item is ReviewComment} */ (item) => {
    if (!isReviewComment(item) || item.workspace !== workspace || item.capture !== capture || ids.has(item.id)) {
      return false;
    }
    ids.add(item.id);
    return true;
  });
}

/** @param {readonly ReviewComment[]} comments @param {ReadonlySet<string>} selectedIds */
export function serializeReviewBrief(comments, selectedIds) {
  const selected = comments.filter((item) => item.status === 'open' && selectedIds.has(item.id));
  if (!selected.length) return '';
  const first = selected[0];
  if (selected.some((item) => item.workspace !== first.workspace || item.capture !== first.capture)) return '';

  // Automatic context is deliberately limited to structural metadata. Keep
  // captured page content, local paths and full URLs out of the handoff.
  const origin = reviewPageOrigin(first.origin);
  const capture = /^\d+$/.test(first.capture) ? first.capture : '(local capture)';
  const lines = [
    '# Design review brief',
    '',
    'Review the requested changes below. Reuse the project\'s existing design system, components, and tokens.',
    'Consider relevant empty, error, mobile, and interaction states. Summarize the changes and what you verified.',
    '',
    '## Capture context',
    `- Capture: ${capture}`,
    ...(origin ? [`- Page origin: ${origin}`] : []),
    `- Viewport: ${first.viewport.w} x ${first.viewport.h} px`,
    '',
    '## Anchored comments',
  ];
  for (const [position, item] of selected.entries()) {
    const tag = /^[a-z][a-z0-9-]*$/i.test(item.element.tag) ? item.element.tag : '(element)';
    lines.push(
      '',
      `### ${position + 1}. ${tag}`,
      `- Outline index (zero-based): ${item.index}`,
      `- Depth: ${item.element.depth}`,
      `- Bounding box (px): x=${item.box.x}, y=${item.box.y}, w=${item.box.w}, h=${item.box.h}`,
      '',
      'Requested change:',
      '',
      ...item.comment.split(/\r\n?|\n/).map((line) => `    ${line}`.trimEnd()),
    );
  }
  return lines.join('\n');
}
