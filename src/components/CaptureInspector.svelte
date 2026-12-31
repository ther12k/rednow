<script lang="ts">
  import { tick } from 'svelte';
  import { api } from '../lib/api';
  import { reviewComments } from '../lib/reviewComments';
  import type { PendingReview } from '../lib/reviewPersistence.mjs';
  import {
    reviewPageOrigin, serializeReviewBrief, type ReviewComment,
  } from '../lib/reviewBrief.mjs';

  let {
    workspacePath,
    captureId,
    onReviewBrief,
  }: {
    workspacePath: string;
    captureId: string;
    onReviewBrief: (workspace: string, brief: string) => void;
  } = $props();

  // Mirrors craft-anything's clean-room capture.json schema
  interface FreqItem {
    count: number;
    value: string;
  }
  interface LayoutBlock {
    tag: string;
    w: number;
    h: number;
    y: number;
    per_row: number;
    pad?: number[];
  }
  interface LayoutWidth {
    width: number;
    page_w: number;
    page_h: number;
    blocks: LayoutBlock[];
  }
  interface OutlineEntry {
    tag: string;
    depth: number;
    color: string;
    font: string;
    text?: string;
    box: { x: number; y: number; w: number; h: number };
  }
  interface CaptureJson {
    title: string;
    url: string;
    viewport: { w: number; h: number };
    design: Record<string, FreqItem[]>;
    layouts: LayoutWidth[];
    a11y: {
      images_without_alt: number;
      landmarks: Record<string, number>;
      lang: string;
      unnamed_controls: number;
      unnamed_examples?: string[];
    };
    headings: { level: number; text: string }[];
    outline: OutlineEntry[];
  }

  function isRecord(value: unknown): value is Record<string, unknown> {
    return typeof value === 'object' && value !== null && !Array.isArray(value);
  }

  function isNumber(value: unknown): value is number {
    return typeof value === 'number' && Number.isFinite(value);
  }

  function isArrayOf<T>(value: unknown, isItem: (item: unknown) => item is T): value is T[] {
    return Array.isArray(value) && value.every(isItem);
  }

  function isNumberRecord(value: unknown): value is Record<string, number> {
    return isRecord(value) && Object.values(value).every(isNumber);
  }

  function isFreqItem(value: unknown): value is FreqItem {
    return (
      isRecord(value) &&
      isNumber(value.count) &&
      typeof value.value === 'string'
    );
  }

  function isLayoutBlock(value: unknown): value is LayoutBlock {
    return (
      isRecord(value) &&
      typeof value.tag === 'string' &&
      isNumber(value.w) &&
      isNumber(value.h) &&
      isNumber(value.y) &&
      isNumber(value.per_row) &&
      (value.pad === undefined || isArrayOf(value.pad, isNumber))
    );
  }

  function isLayoutWidth(value: unknown): value is LayoutWidth {
    return (
      isRecord(value) &&
      isNumber(value.width) &&
      isNumber(value.page_w) &&
      isNumber(value.page_h) &&
      isArrayOf(value.blocks, isLayoutBlock)
    );
  }

  function isOutlineEntry(value: unknown): value is OutlineEntry {
    if (!isRecord(value) || !isRecord(value.box)) return false;
    return (
      typeof value.tag === 'string' &&
      isNumber(value.depth) &&
      typeof value.color === 'string' &&
      typeof value.font === 'string' &&
      (value.text === undefined || typeof value.text === 'string') &&
      isNumber(value.box.x) &&
      isNumber(value.box.y) &&
      isNumber(value.box.w) &&
      isNumber(value.box.h)
    );
  }

  function isCaptureJson(value: unknown): value is CaptureJson {
    if (
      !isRecord(value) ||
      !isRecord(value.viewport) ||
      !isRecord(value.a11y)
    ) {
      return false;
    }
    const a11y = value.a11y;

    return (
      typeof value.title === 'string' &&
      typeof value.url === 'string' &&
      isNumber(value.viewport.w) &&
      isNumber(value.viewport.h) &&
      isRecord(value.design) &&
      Object.values(value.design).every((items) => isArrayOf(items, isFreqItem)) &&
      isArrayOf(value.layouts, isLayoutWidth) &&
      isNumber(a11y.images_without_alt) &&
      isNumberRecord(a11y.landmarks) &&
      typeof a11y.lang === 'string' &&
      isNumber(a11y.unnamed_controls) &&
      (a11y.unnamed_examples === undefined || isArrayOf(a11y.unnamed_examples, (item): item is string => typeof item === 'string')) &&
      isArrayOf(value.headings, (heading): heading is { level: number; text: string } =>
        isRecord(heading) && isNumber(heading.level) && typeof heading.text === 'string'
      ) &&
      isArrayOf(value.outline, isOutlineEntry)
    );
  }

  type Tab = 'overview' | 'tokens' | 'structure' | 'outline' | 'review';

  let data = $state<CaptureJson | null>(null);
  let error = $state<string | null>(null);
  let tab = $state<Tab>('overview');
  let outlineLimit = $state(80);
  let anchorIndex = $state<number | null>(null);
  let commentDraft = $state('');
  let commentInput = $state<HTMLTextAreaElement>();
  let comments = $state.raw<ReviewComment[] | null>(null);
  let selectedIds = $state<Set<string>>(new Set());
  let reviewLoad = $state(0);
  let loadFailed = $state(false);
  let pendingReview = $state.raw<PendingReview | null>(null);
  let commentAdded = $state(false);
  let copied = $state(false);
  let manualBrief = $state('');
  let manualInput = $state<HTMLTextAreaElement>();
  const brief = $derived(serializeReviewBrief(comments ?? [], selectedIds));

  const DESIGN_SECTIONS: { key: string; label: string; swatch: boolean }[] = [
    { key: 'fonts', label: 'Fonts', swatch: false },
    { key: 'text_colors', label: 'Text colors', swatch: true },
    { key: 'backgrounds', label: 'Backgrounds', swatch: true },
    { key: 'font_sizes', label: 'Font sizes', swatch: false },
    { key: 'font_weights', label: 'Font weights', swatch: false },
    { key: 'spacing', label: 'Spacing', swatch: false },
    { key: 'radii', label: 'Radii', swatch: false },
    { key: 'shadows', label: 'Shadows', swatch: false },
    { key: 'max_widths', label: 'Max widths', swatch: false },
  ];

  $effect(() => {
    const workspace = workspacePath;
    const capture = captureId;
    let isCurrent = true;

    data = null;
    error = null;
    anchorIndex = null;
    commentDraft = '';
    commentAdded = false;

    if (workspace && /^\d+$/.test(capture)) {
      api
        .readWorkspaceFile(workspace, `.rednow/captures/${capture}/capture.json`)
        .then(({ content }) => {
          if (!isCurrent) return;
          const parsed: unknown = JSON.parse(content);
          if (!isCaptureJson(parsed)) {
            throw new Error('capture.json has an invalid format');
          }
          data = parsed;
        })
        .catch((e) => {
          if (!isCurrent) return;
          error = `Couldn't read capture.json: ${e}`;
        });
    }

    return () => {
      isCurrent = false;
    };
  });

  $effect(() => {
    const workspace = workspacePath;
    const capture = captureId;
    const request = reviewLoad;
    let isCurrent = true;
    let saveCompleted = false;
    comments = null;
    loadFailed = false;

    const unsubscribe = reviewComments.subscribe(workspace, capture, (pending, saved) => {
      pendingReview = pending;
      if (saved) {
        saveCompleted = true;
        showComments(saved.comments);
        if (saved.change.kind === 'add') commentAdded = true;
      }
    });
    void reviewComments.load(workspace, capture)
      .then(({ comments: loaded }) => {
        if (isCurrent && request === reviewLoad && !saveCompleted) showComments(loaded);
      })
      .catch(() => {
        if (isCurrent && request === reviewLoad && !saveCompleted) loadFailed = true;
      });
    return () => {
      isCurrent = false;
      unsubscribe();
    };
  });

  function showComments(loaded: ReviewComment[]) {
    const previouslyOpen = new Set(comments?.filter((item) => item.status === 'open').map((item) => item.id));
    selectedIds = new Set(loaded
      .filter((item) => item.status === 'open' && (!previouslyOpen.has(item.id) || selectedIds.has(item.id)))
      .map((item) => item.id));
    comments = loaded;
    loadFailed = false;
    copied = false;
    manualBrief = '';
  }

  async function selectAnchor(index: number) {
    if (pendingReview) return;
    commentAdded = false;
    anchorIndex = index;
    await tick();
    commentInput?.focus();
  }

  function addComment(event: SubmitEvent) {
    event.preventDefault();
    const text = commentDraft.trim();
    if (!text || !data || !comments || anchorIndex === null || pendingReview) return;
    const entry = data.outline[anchorIndex];
    commentAdded = false;
    const item: ReviewComment = {
      id: globalThis.crypto?.randomUUID?.() ?? `${Date.now()}-${Math.random().toString(36).slice(2)}`,
      workspace: workspacePath,
      capture: captureId,
      origin: reviewPageOrigin(data.url),
      viewport: { ...data.viewport },
      element: { tag: entry.tag, depth: entry.depth },
      index: anchorIndex,
      box: { ...entry.box },
      comment: text,
      status: 'open',
    };
    void reviewComments.save(workspacePath, captureId, { kind: 'add', item });
    commentDraft = '';
  }

  function selectComment(id: string, selected: boolean) {
    const next = new Set(selectedIds);
    if (selected) next.add(id);
    else next.delete(id);
    selectedIds = next;
    copied = false;
    manualBrief = '';
  }

  function toggleResolved(item: ReviewComment) {
    if (!comments || pendingReview) return;
    const status = item.status === 'open' ? 'resolved' : 'open';
    void reviewComments.save(workspacePath, captureId, { kind: 'status', item, status });
  }

  function discardPendingReview() {
    reviewComments.discard(workspacePath, captureId);
    reviewLoad++;
  }

  async function copyBrief() {
    const text = brief;
    if (!text) return;
    copied = false;
    manualBrief = '';
    try {
      await navigator.clipboard.writeText(text);
      if (text === brief) copied = true;
    } catch {
      if (text !== brief) return;
      manualBrief = text;
      await tick();
      manualInput?.select();
    }
  }

  function counts(list: FreqItem[] | undefined, n = 8): FreqItem[] {
    return (list || []).slice(0, n);
  }
</script>

<div class="inspector">
  {#if pendingReview}
    {@const change = pendingReview.change}
    <div class="review-pending">
      {#if pendingReview.state === 'saving'}
        <span role="status">Saving review change...</span>
      {:else}
        <div class="review-error" role="alert">
          {pendingReview.state === 'conflict'
            ? 'Comments changed in another window. Your change was not saved.'
            : 'Could not confirm that your review change was saved.'}
        </div>
        <p class="review-text">
          {change.kind === 'add' ? 'Draft' : change.status === 'resolved' ? 'Resolve' : 'Reopen'}:
          {change.item.comment}
        </p>
        <div class="review-actions">
          <button onclick={() => reviewComments.retry(workspacePath, captureId)}>Retry Save</button>
          <button onclick={discardPendingReview}>Discard Pending Change</button>
        </div>
      {/if}
    </div>
  {/if}
  {#if error}
    <div class="inspector-error">{error}</div>
  {:else if !data}
    <div class="inspector-loading">Reading capture…</div>
  {:else}
    <div class="inspector-tabs" role="tablist" aria-label="Capture inspector">
      {#each [['overview', 'Overview'], ['tokens', 'Tokens'], ['structure', 'Structure'], ['outline', 'Outline'], ['review', `Review${comments?.length ? ` (${comments.length})` : ''}`]] as [t, label]}
        <button
          role="tab"
          aria-selected={tab === t}
          class:active={tab === t}
          onclick={() => (tab = t as Tab)}
        >{label}</button>
      {/each}
    </div>

    <div class="inspector-body">
      {#if tab === 'overview'}
        <div class="ov-head">
          <h3 class="ov-title">{data.title}</h3>
          <div class="ov-url">{data.url}</div>
          <div class="ov-meta">
            viewport {data.viewport.w}×{data.viewport.h} · lang {data.a11y.lang || '?'}
          </div>
        </div>
        <div class="ov-a11y">
          <div class="kv-row" class:bad={data.a11y.unnamed_controls > 0}>
            <span>Unnamed controls</span><span class="mono">{data.a11y.unnamed_controls}</span>
          </div>
          <div class="kv-row" class:bad={data.a11y.images_without_alt > 0}>
            <span>Images without alt</span><span class="mono">{data.a11y.images_without_alt}</span>
          </div>
          <div class="kv-row">
            <span>Landmarks</span>
            <span class="mono">
              {Object.entries(data.a11y.landmarks || {}).map(([k, v]) => `${k}×${v}`).join(', ') || 'none'}
            </span>
          </div>
        </div>
        <div class="section-title">Headings</div>
        {#each data.headings as h}
          <div class="heading-row h{h.level}">
            <span class="h-badge">h{h.level}</span>
            <span class="heading-text">{h.text}</span>
          </div>
        {/each}

      {:else if tab === 'tokens'}
        {#each DESIGN_SECTIONS as sec}
          {@const items = counts(data.design?.[sec.key])}
          {#if items.length > 0}
            <div class="section-title">{sec.label}</div>
            <div class="token-list">
              {#each items as item}
                <span class="token-chip" title={`${item.count} uses`}>
                  {#if sec.swatch}
                    <span class="swatch" style="background: {item.value}"></span>
                  {/if}
                  <span class="token-value">{item.value}</span>
                  <span class="token-count">{item.count}</span>
                </span>
              {/each}
            </div>
          {/if}
        {/each}

      {:else if tab === 'structure'}
        {#each data.layouts as lay}
          <div class="section-title">
            {lay.width}px layout — {lay.blocks.length} blocks, page {lay.page_w}×{lay.page_h}
          </div>
          <div class="block-list">
            {#each lay.blocks.slice(0, 24) as b}
              <div class="block-row">
                <span class="block-tag">{b.tag}</span>
                <span class="block-geo mono">{b.w}×{b.h} @ y{b.y}</span>
                <span class="block-per mono">{b.per_row}/row</span>
              </div>
            {/each}
            {#if lay.blocks.length > 24}
              <div class="block-more">+{lay.blocks.length - 24} more blocks</div>
            {/if}
          </div>
        {/each}

      {:else if tab === 'outline'}
        <div class="outline-list">
          {#each data.outline.slice(0, outlineLimit) as o, index}
            <button
              class="outline-row"
              class:anchored={anchorIndex === index}
              style:padding-left={`${8 + Math.min(6, Math.max(0, o.depth)) * 8}px`}
              aria-pressed={anchorIndex === index}
              aria-label={`Comment on ${o.tag}${o.text ? `: ${o.text}` : ''} (outline index ${index})`}
              disabled={!!pendingReview}
              onclick={() => selectAnchor(index)}
            >
              <span class="block-tag">{o.tag}</span>
              <span class="outline-text">{o.text || ''}</span>
              <span class="outline-meta mono">{o.font} · {o.color}</span>
            </button>
            {#if anchorIndex === index}
              <form class="review-editor" onsubmit={addComment}>
                <label>
                  Requested change
                  <textarea bind:this={commentInput} bind:value={commentDraft} rows="3" disabled={!!pendingReview}></textarea>
                </label>
                <div class="review-actions">
                  <button disabled={!comments || !commentDraft.trim() || !!pendingReview}>Add Comment</button>
                  {#if commentAdded}
                    <span role="status">Comment added.</span>
                  {/if}
                </div>
                {#if loadFailed}
                  <p class="review-error" role="alert">Could not load review comments.</p>
                  <button type="button" onclick={() => reviewLoad++}>Retry</button>
                {:else if !comments}
                  <span role="status">Loading review comments...</span>
                {/if}
              </form>
            {/if}
          {:else}
            <p class="review-muted">No outline elements captured.</p>
          {/each}
          {#if data.outline.length > outlineLimit}
            <button class="show-more" onclick={() => (outlineLimit += 120)}>
              Show more ({data.outline.length - outlineLimit} hidden)
            </button>
          {/if}
        </div>
      {:else if tab === 'review'}
        {#if loadFailed}
          <p class="review-error" role="alert">Could not load review comments.</p>
          <button class="review-command" onclick={() => reviewLoad++}>Retry</button>
        {:else if !comments}
          <p class="review-muted" role="status">Loading review comments...</p>
        {:else if !comments.length}
          <p class="review-muted">No review comments for this capture.</p>
        {:else}
          <div class="review-actions">
            <button disabled={!brief || !!pendingReview} onclick={copyBrief}>Copy Review Brief</button>
            <button disabled={!brief || !!pendingReview} onclick={() => onReviewBrief(workspacePath, brief)}>
              Send to Agent Studio
            </button>
          </div>
          {#if copied}
            <p role="status">Review brief copied.</p>
          {/if}
          {#if manualBrief}
            <label class="review-editor">
              Clipboard unavailable
              <textarea bind:this={manualInput} value={manualBrief} rows="6" readonly></textarea>
            </label>
          {/if}
          <ul class="review-list">
            {#each comments as item (item.id)}
              <li>
                <div class="review-actions">
                  {#if item.status === 'open'}
                    <label class="include-comment">
                      <input
                        type="checkbox"
                        checked={selectedIds.has(item.id)}
                        disabled={!!pendingReview}
                        aria-label={`Include ${item.element.tag} #${item.index}: ${item.comment.slice(0, 100)}`}
                        onchange={(event) => selectComment(item.id, event.currentTarget.checked)}
                      />
                      Include <span class="mono">{item.element.tag} #{item.index}</span>
                    </label>
                  {:else}
                    <span class="review-muted">Resolved</span>
                    <span class="mono">{item.element.tag} #{item.index}</span>
                  {/if}
                  <button disabled={!!pendingReview} onclick={() => toggleResolved(item)}>
                    {item.status === 'open' ? 'Resolve' : 'Reopen'}
                  </button>
                </div>
                <p class="review-text">{item.comment}</p>
              </li>
            {/each}
          </ul>
        {/if}
      {/if}
    </div>
  {/if}
</div>

<style>
  .inspector {
    display: flex;
    flex-direction: column;
    height: 100%;
    background: var(--bg-app);
    overflow: hidden;
  }

  .inspector-error,
  .inspector-loading {
    padding: 16px;
    font-size: 12px;
    color: var(--text-faint);
  }

  .inspector-error {
    color: var(--red);
    line-height: 1.5;
    word-break: break-word;
  }

  .inspector-tabs {
    display: flex;
    flex-wrap: wrap;
    gap: 2px;
    padding: 4px 8px;
    background: var(--bg-surface);
    border-bottom: 1px solid var(--border-subtle);
  }

  .inspector-tabs button {
    padding: 3px 10px;
    font-size: 11.5px;
    border-radius: 4px;
    color: var(--text-muted);
  }

  .inspector-tabs button.active {
    background: var(--bg-active);
    color: var(--text-main);
    font-weight: 600;
  }

  .inspector-body {
    flex: 1;
    overflow-y: auto;
    padding: 10px 12px;
    font-size: 12px;
  }

  .ov-title {
    font-size: 14px;
    margin: 0 0 4px;
    color: var(--text-main);
    line-height: 1.3;
  }

  .ov-url {
    font-family: var(--font-mono);
    font-size: 11px;
    color: var(--text-muted);
    word-break: break-all;
  }

  .ov-meta {
    margin-top: 2px;
    font-size: 11px;
    color: var(--text-faint);
  }

  .ov-a11y {
    margin-top: 10px;
    border: 1px solid var(--border-subtle);
    border-radius: 6px;
    overflow: hidden;
  }

  .kv-row {
    display: flex;
    justify-content: space-between;
    gap: 10px;
    padding: 5px 10px;
    color: var(--text-secondary);
    border-bottom: 1px solid var(--border-subtle);
  }

  .kv-row:last-child {
    border-bottom: none;
  }

  .kv-row.bad {
    color: var(--amber);
  }

  .mono {
    font-family: var(--font-mono);
    font-size: 11px;
  }

  .section-title {
    margin: 14px 0 6px;
    font-size: 10.5px;
    font-weight: 600;
    letter-spacing: 0.5px;
    color: var(--text-faint);
  }

  .heading-row {
    display: flex;
    align-items: baseline;
    gap: 8px;
    padding: 3px 0;
    color: var(--text-secondary);
    overflow: hidden;
  }

  .h-badge {
    flex-shrink: 0;
    font-family: var(--font-mono);
    font-size: 10px;
    color: var(--accent);
  }

  .heading-row.h1 .heading-text {
    color: var(--text-main);
    font-weight: 600;
  }

  .heading-row.h3 .heading-text,
  .heading-row.h4 .heading-text {
    font-size: 11px;
  }

  .heading-text {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .token-list {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
  }

  .token-chip {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 2px 7px;
    background: var(--bg-panel);
    border: 1px solid var(--border-subtle);
    border-radius: 4px;
    font-size: 10.5px;
    color: var(--text-secondary);
    max-width: 100%;
  }

  .swatch {
    width: 10px;
    height: 10px;
    border-radius: 2px;
    border: 1px solid var(--border-strong);
    flex-shrink: 0;
  }

  .token-value {
    font-family: var(--font-mono);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    max-width: 220px;
  }

  .token-count {
    color: var(--text-faint);
  }

  .block-row,
  .outline-row {
    display: flex;
    align-items: baseline;
    gap: 8px;
    padding: 2px 0;
    color: var(--text-secondary);
  }

  .block-tag {
    flex-shrink: 0;
    font-family: var(--font-mono);
    font-size: 10px;
    color: var(--accent);
    min-width: 44px;
  }

  .block-geo,
  .block-per {
    font-size: 10.5px;
    color: var(--text-faint);
  }

  .block-per {
    margin-left: auto;
  }

  .block-more,
  .outline-meta {
    font-size: 10.5px;
    color: var(--text-faint);
  }

  .block-more {
    padding: 4px 0;
  }

  .outline-text {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--text-secondary);
    flex: 1;
  }

  .outline-meta {
    max-width: 35%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .outline-row {
    width: 100%;
    text-align: left;
    border-radius: 4px;
  }

  .outline-row:hover {
    background: var(--bg-hover);
  }

  .outline-row.anchored {
    background: var(--bg-active);
  }

  .review-editor {
    display: block;
    margin: 6px 0 10px;
    padding: 8px;
    border-left: 2px solid var(--border-strong);
  }

  .review-editor textarea {
    display: block;
    width: 100%;
    margin: 4px 0 6px;
    padding: 6px 8px;
    resize: vertical;
  }

  .review-actions,
  .include-comment {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
    overflow-wrap: anywhere;
  }

  .review-actions button,
  .review-editor button,
  .review-command {
    padding: 4px 8px;
    border-radius: 4px;
    background: var(--bg-hover);
    color: var(--text-main);
  }

  .review-actions button:disabled {
    opacity: 0.5;
  }

  .review-list {
    margin: 8px 0 0;
    padding: 0;
    list-style: none;
  }

  .review-pending {
    overflow: auto;
    max-height: 40%;
    padding: 8px 12px;
    font-size: 12px;
    border-bottom: 1px solid var(--border-subtle);
  }

  .review-pending .review-actions {
    margin-top: 6px;
  }

  .review-list li {
    border-top: 1px solid var(--border-subtle);
    padding: 8px 0;
  }

  .review-text {
    margin: 6px 0 0;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }

  .review-muted {
    color: var(--text-muted);
  }

  .review-error {
    color: var(--red);
  }

  .show-more {
    margin: 8px 0;
    padding: 3px 10px;
    background: var(--bg-hover);
    border-radius: 4px;
    font-size: 11px;
    color: var(--text-muted);
  }
</style>
