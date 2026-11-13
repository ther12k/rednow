<script lang="ts">
  import { onMount, onDestroy, untrack } from 'svelte';
  import { api } from '../lib/api';
  import type { DevServerConfig, PreviewCaptureEvent } from '../lib/types';
  import CaptureInspector from './CaptureInspector.svelte';

  let {
    workspacePath = '',
    initialUrl = '',
  }: {
    workspacePath: string;
    initialUrl?: string;
  } = $props();

  let configs = $state<DevServerConfig[]>([]);
  let runningIds = $state<Set<string>>(new Set());
  // Navigation state starts empty; the initialUrl effect below drives the first load
  let urlInput = $state('');
  let currentUrl = $state('');
  let iframeKey = $state(0);
  let viewport = $state<'full' | 1440 | 390>('full');

  // Navigation stack we control (cross-origin iframes hide their own history)
  let history = $state<string[]>([]);
  let historyIndex = $state(-1);

  let unlistenStatus: (() => void) | null = null;
  let unlistenCapture: (() => void) | null = null;
  let unlistenGit: (() => void) | null = null;
  let captureState = $state<PreviewCaptureEvent | null>(null);
  let inspectDir = $state('');
  let mode = $state<'page' | 'inspect'>('page');
  let autoReload = $state(true);
  let reloadTimer: ReturnType<typeof setTimeout> | null = null;

  // Wonder parity: previewAutoReload — reload local previews when the
  // workspace's files change (git watcher events, debounced).
  function scheduleAutoReload() {
    if (!autoReload || !currentUrl || mode !== 'page') return;
    if (!/^https?:\/\/(localhost|127\.0\.0\.1)/.test(currentUrl)) return;
    if (reloadTimer) clearTimeout(reloadTimer);
    reloadTimer = setTimeout(() => {
      reloadTimer = null;
      iframeKey++;
    }, 800);
  }

  function navigate(url: string, pushHistory = true) {
    const trimmed = url.trim();
    if (!trimmed) return;
    const normalized = /^https?:\/\//.test(trimmed) ? trimmed : `http://${trimmed}`;
    if (pushHistory) {
      history = [...history.slice(0, historyIndex + 1), normalized];
      historyIndex = history.length - 1;
    }
    currentUrl = normalized;
    urlInput = normalized;
    iframeKey++;
  }

  function goBack() {
    if (historyIndex > 0) {
      historyIndex--;
      navigate(history[historyIndex], false);
    }
  }

  function goForward() {
    if (historyIndex < history.length - 1) {
      historyIndex++;
      navigate(history[historyIndex], false);
    }
  }

  function reload() {
    iframeKey++;
  }

  function onServerSelect(label: string) {
    const cfg = configs.find((c) => c.label === label);
    if (cfg) navigate(`http://localhost:${cfg.port}`);
  }

  onMount(async () => {
    try {
      configs = await api.detectDevServers(workspacePath);
    } catch {
      /* no configs */
    }

    unlistenStatus = await api.onDevServerStatus((payload) => {
      const next = new Set(runningIds);
      if (payload.running) next.add(payload.id);
      else next.delete(payload.id);
      runningIds = next;
    });

    unlistenCapture = await api.onPreviewCapture((payload) => {
      captureState = payload;
      if (payload.stage === 'done' && payload.directory) {
        inspectDir = payload.directory;
      }
    });

    unlistenGit = await api.onGitChanged(() => scheduleAutoReload());
  });

  onDestroy(() => {
    if (unlistenStatus) unlistenStatus();
    if (unlistenCapture) unlistenCapture();
    if (unlistenGit) unlistenGit();
    if (reloadTimer) clearTimeout(reloadTimer);
  });

  // Keep our own ref on the repo watcher so reloads work while any preview
  // is open, regardless of which sidebar tab is active.
  $effect(() => {
    const repoPath = workspacePath;
    if (repoPath) {
      api.watchGitStatus(repoPath).catch(() => {});
      return () => {
        api.unwatchGitStatus(repoPath).catch(() => {});
      };
    }
  });

  // Follow external navigation requests (e.g. the Servers tab Preview button)
  $effect(() => {
    if (initialUrl) {
      untrack(() => navigate(initialUrl));
    }
  });
</script>

<div class="preview-panel">
  <div class="preview-toolbar">
    <div class="nav-buttons">
      <button onclick={goBack} disabled={historyIndex <= 0} title="Back">←</button>
      <button onclick={goForward} disabled={historyIndex >= history.length - 1} title="Forward">→</button>
      <button onclick={reload} disabled={!currentUrl} title="Reload">⟳</button>
    </div>

    {#if configs.length > 0}
      <select
        class="server-select"
        onchange={(e) => onServerSelect(e.currentTarget.value)}
        title="Running servers first — pick to preview"
      >
        <option value="">Server…</option>
        {#each [...configs].sort((a, b) => Number(runningIds.has(b.label)) - Number(runningIds.has(a.label))) as cfg}
          <option value={cfg.label}>
            {runningIds.has(cfg.label) ? '● ' : ''}{cfg.label}
          </option>
        {/each}
      </select>
    {/if}

    <input
      class="url-input"
      type="text"
      bind:value={urlInput}
      placeholder="http://localhost:5173"
      onkeydown={(e) => e.key === 'Enter' && navigate(urlInput)}
    />

    <div class="viewport-presets">
      {#each [['full', '🖥'], [1440, '1440'], [390, '📱']] as [mode, label]}
        <button
          class:preset-active={viewport === mode}
          onclick={() => (viewport = mode as typeof viewport)}
          title={mode === 'full' ? 'Full width' : `${mode}px viewport`}
        >{label}</button>
      {/each}
    </div>

    <button
      class="btn-external"
      onclick={() => currentUrl && api.openExternalUrl(currentUrl).catch(console.error)}
      disabled={!currentUrl}
      title="Open in system browser"
    >↗</button>

    <button
      class="btn-external btn-capture"
      onclick={() => (autoReload = !autoReload)}
      class:preset-active={autoReload}
      title={autoReload ? 'Auto-reload on file changes: ON' : 'Auto-reload on file changes: OFF'}
    >↻</button>

    <button
      class="btn-external btn-capture"
      onclick={() => {
        if (!currentUrl || captureState?.stage === 'running') return;
        captureState = { stage: 'running', message: 'Starting capture…', directory: null };
        api.previewCapture(currentUrl, workspacePath).catch((e) => {
          captureState = { stage: 'error', message: String(e), directory: null };
        });
      }}
      disabled={!currentUrl || captureState?.stage === 'running'}
      title="Capture this page (clean-room: screenshots, layout, tokens)"
    >📸</button>
  </div>

  {#if captureState}
    <div class="capture-status" class:error={captureState.stage === 'error'}>
      <span class="capture-msg">
        {captureState.stage === 'running' ? '⏳ ' : captureState.stage === 'done' ? '✅ ' : '⚠️ '}
        {captureState.message}
      </span>
      {#if captureState.directory}
        <button
          class="btn-reveal"
          onclick={() => {
            mode = 'inspect';
          }}
          disabled={mode === 'inspect'}
        >
          Inspect
        </button>
        <button
          class="btn-reveal"
          onclick={() => {
            const dir = captureState?.directory;
            if (dir) api.revealInFileManager(dir).catch(console.error);
          }}
        >
          Reveal
        </button>
        <button
          class="btn-reveal"
          onclick={() => captureState = null}
        >
          ✕
        </button>
      {/if}
    </div>
  {/if}

  <div class="preview-viewport" data-mode={viewport}>
    {#if mode === 'inspect' && inspectDir}
      <div class="inspect-wrap">
        <div class="inspect-bar">
          <button class="btn-reveal" onclick={() => (mode = 'page')}>← Back to page</button>
          <span class="inspect-hint">Measured from the latest capture (clean-room)</span>
        </div>
        <div class="inspect-body">
          <CaptureInspector captureDir={inspectDir} />
        </div>
      </div>
    {:else if currentUrl}
      {#key iframeKey}
        <iframe src={currentUrl} title="App preview"></iframe>
      {/key}
    {:else}
      <div class="preview-empty">
        <div class="empty-icon">🌐</div>
        <p>Start a dev server in the <strong>Servers</strong> tab<br />or enter a URL above.</p>
      </div>
    {/if}
  </div>
</div>

<style>
  .preview-panel {
    display: flex;
    flex-direction: column;
    height: 100%;
    background: var(--bg-app);
  }

  .preview-toolbar {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 4px 8px;
    background: var(--bg-surface);
    border-bottom: 1px solid var(--border-subtle);
  }

  .nav-buttons {
    display: flex;
    gap: 2px;
  }

  .nav-buttons button,
  .viewport-presets button,
  .btn-external {
    padding: 3px 7px;
    font-size: 12px;
    border-radius: 4px;
    color: var(--text-muted);
    transition: background 0.15s, color 0.15s;
  }

  .nav-buttons button:hover:not(:disabled),
  .viewport-presets button:hover,
  .btn-external:hover:not(:disabled) {
    background: var(--bg-hover);
    color: var(--text-main);
  }

  .nav-buttons button:disabled,
  .btn-external:disabled {
    opacity: 0.35;
    cursor: default;
  }

  .server-select {
    max-width: 150px;
    font-size: 11px;
    padding: 3px 4px;
    background: var(--bg-panel);
    color: var(--text-main);
    border: 1px solid var(--border-strong);
    border-radius: 4px;
  }

  .url-input {
    flex: 1;
    min-width: 80px;
    padding: 3px 8px;
    font-size: 12px;
    font-family: var(--font-mono);
  }

  .viewport-presets {
    display: flex;
    gap: 2px;
  }

  .viewport-presets .preset-active {
    background: var(--accent-faint);
    color: var(--text-main);
    font-weight: 600;
  }

  .capture-status {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 3px 8px;
    background: var(--bg-panel);
    border-bottom: 1px solid var(--border-subtle);
    font-size: 11px;
    color: var(--text-muted);
  }

  .capture-status.error .capture-msg {
    color: var(--red);
  }

  .capture-msg {
    flex: 1;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-family: var(--font-mono);
  }

  .btn-reveal {
    flex-shrink: 0;
    padding: 1px 6px;
    font-size: 10.5px;
    border-radius: 3px;
    background: var(--bg-hover);
    color: var(--text-main);
  }

  .preview-viewport {
    flex: 1;
    overflow: auto;
    display: flex;
    justify-content: center;
    background: var(--bg-app);
  }

  .inspect-wrap {
    display: flex;
    flex-direction: column;
    width: 100%;
    height: 100%;
  }

  .inspect-bar {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 4px 8px;
    background: var(--bg-surface);
    border-bottom: 1px solid var(--border-subtle);
    flex-shrink: 0;
  }

  .inspect-hint {
    font-size: 10.5px;
    color: var(--text-faint);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .inspect-body {
    flex: 1;
    overflow: hidden;
  }

  .preview-viewport[data-mode='full'] iframe {
    width: 100%;
  }

  .preview-viewport[data-mode='1440'] iframe {
    width: 1440px;
  }

  .preview-viewport[data-mode='390'] iframe {
    width: 390px;
    border-left: 1px solid var(--border-strong);
    border-right: 1px solid var(--border-strong);
  }

  iframe {
    height: 100%;
    border: none;
    background: white;
    flex-shrink: 0;
  }

  .preview-empty {
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 8px;
    color: var(--text-faint);
    font-size: 12.5px;
    text-align: center;
  }

  .empty-icon {
    font-size: 30px;
    opacity: 0.5;
  }
</style>
