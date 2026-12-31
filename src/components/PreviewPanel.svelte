<script lang="ts">
  import { onMount, onDestroy, untrack } from 'svelte';
  import { api } from '../lib/api';
  import type { DevServerConfig, PreviewCaptureEvent } from '../lib/types';
  import type { UnlistenFn } from '@tauri-apps/api/event';
  import { captureState } from '../lib/captureState.svelte';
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

  let unlistenStatus: UnlistenFn | null = null;
  let unlistenCapture: UnlistenFn | null = null;
  let unlistenGit: UnlistenFn | null = null;
  let inspectDir = $state('');
  let mode = $state<'page' | 'inspect'>('page');
  let autoReload = $state(true);
  let reloadTimer: ReturnType<typeof setTimeout> | null = null;
  let disposed = false;
  let configRequestId = 0;
  let serverSnapshotRequestId = 0;
  let serverEventVersion = 0;
  let observedWorkspace = $state<string | null>(null);
  // WebKitGTK cannot reliably distinguish iframe-originated Tauri IPC from
  // the privileged app window. Keep arbitrary pages external on Linux.
  const inlinePreviewAllowed = !navigator.userAgent.toLowerCase().includes('linux');

  function isReloadableLocalUrl(value: string): boolean {
    try {
      const parsed = new URL(value);
      return (
        (parsed.protocol === 'http:' || parsed.protocol === 'https:') &&
        ['localhost', '127.0.0.1', '[::1]'].includes(parsed.hostname.toLowerCase())
      );
    } catch {
      return false;
    }
  }

  function clearReloadTimer() {
    if (reloadTimer) clearTimeout(reloadTimer);
    reloadTimer = null;
  }

  // Reload only for an exact loopback origin over HTTP(S). Re-check every
  // relevant value when the debounced callback fires, not just when scheduled.
  function scheduleAutoReload() {
    if (
      !inlinePreviewAllowed ||
      !autoReload ||
      !currentUrl ||
      urlInput.trim() !== currentUrl ||
      mode !== 'page' ||
      !isReloadableLocalUrl(currentUrl)
    ) {
      clearReloadTimer();
      return;
    }

    clearReloadTimer();
    const scheduledWorkspace = workspacePath;
    const scheduledUrl = currentUrl;
    const scheduledInput = urlInput.trim();
    reloadTimer = setTimeout(() => {
      reloadTimer = null;
      if (
        disposed ||
        scheduledWorkspace !== workspacePath ||
        scheduledUrl !== currentUrl ||
        scheduledInput !== urlInput.trim() ||
        !inlinePreviewAllowed ||
        !autoReload ||
        mode !== 'page' ||
        !isReloadableLocalUrl(currentUrl)
      ) {
        return;
      }
      iframeKey++;
    }, 800);
  }

  async function loadConfigs(path: string) {
    const thisRequest = ++configRequestId;
    configs = [];
    if (!path) return;
    try {
      const result = await api.detectDevServers(path);
      if (!disposed && thisRequest === configRequestId && path === workspacePath) {
        configs = result;
      }
    } catch {
      if (!disposed && thisRequest === configRequestId && path === workspacePath) {
        configs = [];
      }
    }
  }

  async function loadServerStatus(path: string) {
    const request = ++serverSnapshotRequestId;
    const version = serverEventVersion;
    if (!path) return;
    try {
      const snapshot = await api.getDevServerSnapshot(path);
      if (disposed || request !== serverSnapshotRequestId || path !== workspacePath) return;
      if (version !== serverEventVersion) {
        void loadServerStatus(path);
        return;
      }
      runningIds = new Set(snapshot.servers.map((server) => server.id));
    } catch (error) {
      if (!disposed && request === serverSnapshotRequestId) {
        console.error('Failed to load dev server status:', error);
      }
    }
  }

  function navigate(url: string, pushHistory = true) {
    const trimmed = url.trim();
    if (!trimmed) return;
    const normalized = /^https?:\/\//i.test(trimmed) ? trimmed : `http://${trimmed}`;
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

  async function retainListener(
    register: () => Promise<UnlistenFn>,
    assign: (unlisten: UnlistenFn) => void
  ): Promise<boolean> {
    const unlisten = await register();
    if (disposed) {
      unlisten();
      return false;
    }
    assign(unlisten);
    return true;
  }

  async function setupListeners() {
    try {
      if (!(await retainListener(
        () => api.onDevServerStatus((payload) => {
          if (disposed || payload.workspace_path !== workspacePath) return;
          serverEventVersion++;
          void loadServerStatus(workspacePath);
        }),
        (unlisten) => (unlistenStatus = unlisten)
      ))) return;
      void loadServerStatus(workspacePath);

      // Capture events are tracked app-wide (App.svelte) so closing this pane
      // mid-capture cannot orphan the result. Only mirror the artifact path
      // locally when completion belongs to the workspace shown here.
      if (!(await retainListener(
        () => api.onPreviewCapture((payload) => {
          if (disposed) return;
          if (payload.workspace !== workspacePath) return;
          if (payload.stage === 'done' && payload.directory) {
            inspectDir = payload.directory;
          }
        }),
        (unlisten) => (unlistenCapture = unlisten)
      ))) return;

      await retainListener(
        () => api.onGitChanged((payload) => {
          if (!disposed && payload.repo_path === workspacePath) scheduleAutoReload();
        }),
        (unlisten) => (unlistenGit = unlisten)
      );
    } catch (e) {
      if (!disposed) console.error('Failed to subscribe to preview events:', e);
    }
  }

  onMount(() => {
    void setupListeners();
  });

  onDestroy(() => {
    disposed = true;
    configRequestId++;
    serverSnapshotRequestId++;
    clearReloadTimer();
    if (unlistenStatus) unlistenStatus();
    if (unlistenCapture) unlistenCapture();
    if (unlistenGit) unlistenGit();
  });

  $effect.pre(() => {
    const path = workspacePath;
    const enabled = autoReload;
    const url = currentUrl;
    const input = urlInput.trim();
    const currentMode = mode;

    if (path !== observedWorkspace) {
      observedWorkspace = path;
      clearReloadTimer();
      // Restore the capture result only for the workspace that owns it.
      inspectDir =
        captureState.lastEvent?.workspace === path &&
        captureState.lastEvent.stage === 'done' &&
        captureState.lastEvent.directory
          ? captureState.lastEvent.directory
          : '';
      mode = 'page';
      runningIds = new Set();
      serverEventVersion++;
      void loadConfigs(path);
      void loadServerStatus(path);
    }

    if (
      !enabled ||
      !url ||
      input !== url ||
      currentMode !== 'page' ||
      !isReloadableLocalUrl(url)
    ) {
      clearReloadTimer();
    }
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

    {#if inlinePreviewAllowed}
      <div class="viewport-presets">
        {#each [['full', '🖥'], [1440, '1440'], [390, '📱']] as [mode, label]}
          <button
            class:preset-active={viewport === mode}
            onclick={() => (viewport = mode as typeof viewport)}
            title={mode === 'full' ? 'Full width' : `${mode}px viewport`}
          >{label}</button>
        {/each}
      </div>
    {/if}

    <button
      class="btn-external"
      onclick={() => currentUrl && api.openExternalUrl(currentUrl).catch(console.error)}
      disabled={!currentUrl}
      title="Open in system browser"
    >↗</button>

    {#if inlinePreviewAllowed}
      <button
        class="btn-external btn-capture"
        onclick={() => (autoReload = !autoReload)}
        class:preset-active={autoReload}
        title={autoReload ? 'Auto-reload on file changes: ON' : 'Auto-reload on file changes: OFF'}
      >↻</button>
    {/if}

    <button
      class="btn-external btn-capture"
      onclick={() => {
        const targetWorkspace = workspacePath;
        const targetUrl = currentUrl;
        if (!targetUrl || !targetWorkspace || captureState.requestWorkspace) return;
        captureState.requestWorkspace = targetWorkspace;
        captureState.lastEvent = {
          stage: 'running',
          message: 'Starting capture…',
          directory: null,
          workspace: targetWorkspace,
        };
        api.previewCapture(targetUrl, targetWorkspace).catch((e) => {
          if (captureState.requestWorkspace !== targetWorkspace) return;
          captureState.requestWorkspace = null;
          if (workspacePath === targetWorkspace) {
            captureState.lastEvent = {
              stage: 'error',
              message: String(e),
              directory: null,
              workspace: targetWorkspace,
            };
          }
        });
      }}
      disabled={!currentUrl || !workspacePath || captureState.requestWorkspace !== null}
      title={captureState.requestWorkspace && captureState.requestWorkspace !== workspacePath
        ? 'A capture is still running for another workspace'
        : 'Capture this page (clean-room: screenshots, layout, tokens)'}
      aria-label="Capture this page"
    >📸</button>
  </div>

  {#if captureState.lastEvent && captureState.lastEvent.workspace === workspacePath}
    {@const status = captureState.lastEvent}
    <div class="capture-status" class:error={status.stage === 'error'}>
      <span class="capture-msg">
        {status.stage === 'running' ? '⏳ ' : status.stage === 'done' ? '✅ ' : '⚠️ '}
        {status.message}
      </span>
      {#if status.directory}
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
            if (status.directory) api.revealInFileManager(status.directory).catch(console.error);
          }}
        >
          Reveal
        </button>
        <button
          class="btn-reveal"
          onclick={() => (captureState.lastEvent = null)}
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
    {:else if currentUrl && !inlinePreviewAllowed}
      <div class="preview-empty">
        <div class="empty-icon">↗</div>
        <p>
          Embedded preview is disabled on Linux to keep project pages isolated from Rednow's
          native commands.
        </p>
        <button
          class="btn-open-external"
          onclick={() => currentUrl && api.openExternalUrl(currentUrl).catch(console.error)}
        >
          Open in system browser ↗
        </button>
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
    flex-wrap: wrap;
    align-items: center;
    gap: 4px 6px;
    padding: 4px 8px;
    background: var(--bg-surface);
    border-bottom: 1px solid var(--border-subtle);
  }

  /* Actions must stay reachable at the 320 px pane minimum; wrapping the
     toolbar is preferable to clipping the only external-open control. */
  .preview-toolbar > button,
  .preview-toolbar > .nav-buttons,
  .preview-toolbar > .viewport-presets,
  .preview-toolbar > .btn-external {
    flex-shrink: 0;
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
    flex: 1 1 120px;
    min-width: 80px;
    padding: 3px 8px;
    font-size: 12px;
    font-family: var(--font-mono);
  }

  .server-select {
    flex: 0 1 110px;
    min-width: 80px;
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

  /* Linux fallback: the primary action must not depend on toolbar width. */
  .btn-open-external {
    margin-top: 4px;
    padding: 6px 14px;
    font-size: 12.5px;
    border-radius: 5px;
    color: var(--text-main);
    background: var(--bg-hover);
    border: 1px solid var(--border-subtle);
  }

  .btn-open-external:hover {
    background: var(--bg-surface);
    border-color: var(--text-faint);
  }

  .preview-empty p {
    max-width: 280px;
    margin: 0;
  }
</style>
