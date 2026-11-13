<script lang="ts">
  import { api } from '../lib/api';

  let {
    captureDir = '',
  }: {
    captureDir: string;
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

  type Tab = 'overview' | 'tokens' | 'structure' | 'outline';

  let data = $state<CaptureJson | null>(null);
  let error = $state<string | null>(null);
  let tab = $state<Tab>('overview');
  let outlineLimit = $state(80);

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
    const dir = captureDir;
    if (!dir) {
      data = null;
      return;
    }
    tab = 'overview';
    outlineLimit = 80;
    error = null;
    api
      .readFile(`${dir.replace(/\/$/, '')}/capture.json`)
      .then((raw) => {
        data = JSON.parse(raw) as CaptureJson;
      })
      .catch((e) => {
        error = `Couldn't read capture.json: ${e}`;
      });
  });

  function counts(list: FreqItem[] | undefined, n = 8): FreqItem[] {
    return (list || []).slice(0, n);
  }
</script>

<div class="inspector">
  {#if error}
    <div class="inspector-error">{error}</div>
  {:else if !data}
    <div class="inspector-loading">Reading capture…</div>
  {:else}
    <div class="inspector-tabs" role="tablist" aria-label="Capture inspector">
      {#each [['overview', 'Overview'], ['tokens', 'Tokens'], ['structure', 'Structure'], ['outline', 'Outline']] as [t, label]}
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
          {#each data.outline.slice(0, outlineLimit) as o}
            <div class="outline-row" style="padding-left: {8 + Math.max(0, o.depth) * 12}px">
              <span class="block-tag">{o.tag}</span>
              <span class="outline-text">{o.text || ''}</span>
              <span class="outline-meta mono">{o.font} · {o.color}</span>
            </div>
          {/each}
          {#if data.outline.length > outlineLimit}
            <button class="show-more" onclick={() => (outlineLimit += 120)}>
              Show more ({data.outline.length - outlineLimit} hidden)
            </button>
          {/if}
        </div>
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
    flex-shrink: 0;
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
