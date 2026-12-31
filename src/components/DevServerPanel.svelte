<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '../lib/api';
  import type { DevServerConfig, DevServerInfo, DevServerTarget } from '../lib/types';

  let {
    workspacePath = '',
    onPreviewServer,
  }: {
    workspacePath: string;
    onPreviewServer?: (server: DevServerTarget) => void;
  } = $props();

  let configs = $state<DevServerConfig[]>([]);
  let runningServers = $state<Record<string, DevServerInfo>>({});
  let pending = $state<Record<string, boolean>>({});
  let bufferedLogs = $state<string[]>([]);
  let notices = $state<string[]>([]);
  let statusError = $state('');
  let listenerError = $state('');
  let logContainer: HTMLDivElement;
  let disposed = false;
  let workspaceVersion = 0;
  let configRequest = 0;
  let snapshotRequest = 0;
  let logRequest = 0;
  let canonicalWorkspace: string | null = null;
  let canonicalForPath = '';
  let logTimer: ReturnType<typeof setTimeout> | null = null;
  let unlistenLog: (() => void) | null = null;
  let unlistenStatus: (() => void) | null = null;
  let lastHistories: Record<string, string[]> = {};
  let clearedHistories: Record<string, string[]> = {};

  // Keep active servers visible and stoppable even if their script was removed
    // or its detected command changed while the process was running.
  let visibleConfigs = $derived.by(() => {
    const result = [...configs];
    const labels = new Set(result.map((cfg) => cfg.label));
    for (const server of Object.values(runningServers)) {
      if (!labels.has(server.id)) {
        result.push({ label: server.id, command: server.command, framework: '' });
      }
    }
    return result;
  });
  let logs = $derived([...notices, ...bufferedLogs].slice(-500));

  function current(path: string, version: number) {
    return !disposed && path === workspacePath && version === workspaceVersion;
  }

  function note(message: string) {
    notices = [...notices, message].slice(-20);
  }

  async function refreshConfigs(path = workspacePath, version = workspaceVersion) {
    const request = ++configRequest;
    if (!path) return;
    try {
      const detected = await api.detectDevServers(path);
      if (!current(path, version) || request !== configRequest) return;
      configs = detected;
      scheduleLogs(path, version);
    } catch (e) {
      if (current(path, version) && request === configRequest) {
        configs = [];
        note(`>>> Failed to detect servers: ${e}`);
      }
    }
  }

  async function refreshSnapshot(path: string, version: number) {
    const request = ++snapshotRequest;
    if (!path) return;
    try {
      const snapshot = await api.getDevServerSnapshot(path);
      if (!current(path, version) || request !== snapshotRequest) return;
      canonicalWorkspace = snapshot.workspace_path;
      canonicalForPath = path;
      runningServers = Object.fromEntries(snapshot.servers.map((server) => [server.id, server]));
      statusError = '';
      scheduleLogs(path, version);
    } catch (e) {
      if (current(path, version) && request === snapshotRequest) {
        runningServers = {};
        canonicalWorkspace = null;
        statusError = `Unable to restore server status: ${e}`;
      }
    }
  }

  // Suppress the portion present when Clear was pressed, even as the backend's
  // bounded buffer rolls over. New output remains visible.
  function afterClear(id: string, lines: string[]): string[] {
    const cleared = clearedHistories[id];
    if (!cleared?.length) return lines;
    for (let overlap = Math.min(cleared.length, lines.length); overlap > 0; overlap--) {
      if (cleared.slice(-overlap).every((line, index) => line === lines[index])) {
        return lines.slice(overlap);
      }
    }
    return lines;
  }

  async function refreshLogs(path: string, version: number) {
    const request = ++logRequest;
    const ids = [...new Set([...configs.map((cfg) => cfg.label), ...Object.keys(runningServers)])];
    try {
      const histories = await Promise.all(ids.map(async (id) => [id, await api.getDevServerLogs(id, path)] as const));
      if (!current(path, version) || request !== logRequest) return;
      lastHistories = Object.fromEntries(histories);
      bufferedLogs = histories.flatMap(([id, lines]) => {
        const visible = afterClear(id, lines);
        return visible.length ? [`>>> ${id}`, ...visible] : [];
      }).slice(-500);
      setTimeout(() => {
        if (!disposed && logContainer) logContainer.scrollTop = logContainer.scrollHeight;
      }, 0);
    } catch (e) {
      if (current(path, version) && request === logRequest) note(`>>> Failed to load server logs: ${e}`);
    }
  }

  function scheduleLogs(path: string, version: number) {
    if (!current(path, version) || logTimer) return;
    logTimer = setTimeout(() => {
      logTimer = null;
      if (current(path, version)) void refreshLogs(path, version);
    }, 80);
  }

  function eventBelongsToWorkspace(path: string) {
    // Before the canonical snapshot is available, reconcile rather than assume
    // a label identifies the current workspace.
    return !canonicalWorkspace || canonicalForPath !== workspacePath || path === canonicalWorkspace;
  }

  onMount(() => {
    void (async () => {
      try {
        const stopLog = await api.onDevServerLog((event) => {
          if (!disposed && eventBelongsToWorkspace(event.workspace_path)) {
            scheduleLogs(workspacePath, workspaceVersion);
          }
        });
        if (disposed) { stopLog(); return; }
        unlistenLog = stopLog;
        const stopStatus = await api.onDevServerStatus((event) => {
          if (!disposed && eventBelongsToWorkspace(event.workspace_path)) {
            void refreshSnapshot(workspacePath, workspaceVersion);
          }
        });
        if (disposed) { stopStatus(); return; }
        unlistenStatus = stopStatus;
        listenerError = '';
        // Listening first and then querying closes the remount subscription gap.
        if (workspacePath) void refreshSnapshot(workspacePath, workspaceVersion);
      } catch (e) {
        if (!disposed) listenerError = `Unable to subscribe to server updates: ${e}. Refresh to check status.`;
      }
    })();

    return () => {
      disposed = true;
      workspaceVersion++;
      if (logTimer) clearTimeout(logTimer);
      unlistenLog?.();
      unlistenStatus?.();
    };
  });

  $effect(() => {
    const path = workspacePath;
    const version = ++workspaceVersion;
    configRequest++;
    snapshotRequest++;
    logRequest++;
    if (logTimer) clearTimeout(logTimer);
    logTimer = null;
    canonicalWorkspace = null;
    canonicalForPath = '';
    configs = [];
    runningServers = {};
    pending = {};
    bufferedLogs = [];
    notices = [];
    lastHistories = {};
    clearedHistories = {};
    statusError = '';
    if (path) {
      void refreshConfigs(path, version);
      void refreshSnapshot(path, version);
    }
  });

  async function startServer(cfg: DevServerConfig) {
    const path = workspacePath;
    const version = workspaceVersion;
    if (!path || pending[cfg.label]) return;
    pending[cfg.label] = true;
    try {
      await api.startDevServer(cfg.label, path, cfg.command);
    } catch (e) {
      if (current(path, version)) note(`>>> Error starting ${cfg.label}: ${e}`);
    } finally {
      if (current(path, version)) {
        delete pending[cfg.label];
        void refreshSnapshot(path, version);
      }
    }
  }

  async function stopServer(cfg: DevServerConfig) {
    const path = workspacePath;
    const version = workspaceVersion;
    const server = runningServers[cfg.label];
    if (!path || !server || pending[cfg.label]) return;
    pending[cfg.label] = true;
    try {
      await api.stopDevServer(cfg.label, path, server.generation);
    } catch (e) {
      if (current(path, version)) note(`>>> Error stopping ${cfg.label}: ${e}`);
    } finally {
      if (current(path, version)) {
        delete pending[cfg.label];
        void refreshSnapshot(path, version);
      }
    }
  }

  function clearLogs() {
    clearedHistories = Object.fromEntries(Object.entries(lastHistories).map(([id, lines]) => [id, [...lines]]));
    bufferedLogs = [];
    notices = [];
  }

  function openPreview(id: string) {
    const server = runningServers[id];
    if (server?.phase !== 'ready' || !server.url) return;
    if (onPreviewServer) onPreviewServer({ id, generation: server.generation });
    else api.openExternalUrl(server.url).catch((err) => console.error('Failed to open external preview:', err));
  }
</script>

<div class="devserver-panel">
  <div class="devserver-header">
    <span class="title">🚀 DEV SERVERS & LIVE PREVIEW</span>
    <button class="btn-refresh" onclick={() => { void refreshConfigs(); if (workspacePath) void refreshSnapshot(workspacePath, workspaceVersion); }} title="Refresh server status and configurations">🔄</button>
  </div>

  <div class="configs-list">
    {#if listenerError}<div class="status-error" role="status">{listenerError}</div>{/if}
    {#if statusError}<div class="status-error" role="status">{statusError}</div>{/if}
    {#if visibleConfigs.length === 0}
      <div class="empty-hint">
        No standard dev scripts detected in package.json, manage.py, or go.mod.
      </div>
    {:else}
      {#each visibleConfigs as cfg (cfg.label)}
        {@const server = runningServers[cfg.label]}
        <div class="config-card" class:running={server?.phase === 'ready'}>
          <div class="card-info">
            <span class="cfg-name">{cfg.label}</span>
            <span class="cfg-cmd">{server?.command ?? cfg.command}</span>
            {#if server}
              <span class="cfg-cmd" role="status">{server.url ?? (server.phase === 'starting' ? 'Starting...' : 'Preview URL not verified')}</span>
            {/if}
          </div>

          <div class="card-actions">
            {#if server}
              {#if server.phase === 'ready' && server.url}
                <button class="btn-preview" onclick={() => openPreview(server.id)}>🌐 Preview</button>
              {/if}
              <button class="btn-stop" disabled={!!pending[cfg.label]} onclick={() => stopServer(cfg)}>
                ⏹ Stop
              </button>
            {:else}
              <button class="btn-start" disabled={!!pending[cfg.label] || !!statusError} onclick={() => startServer(cfg)}>
                ▶ Start
              </button>
            {/if}
          </div>
        </div>
      {/each}
    {/if}
  </div>

  <div class="logs-header">
    <span>SERVER LOGS</span>
    {#if logs.length > 0}
      <button class="btn-clear" onclick={clearLogs}>Clear</button>
    {/if}
  </div>

  <div class="logs-viewport" bind:this={logContainer}>
    {#if logs.length === 0}
      <span class="logs-empty">Logs will appear here when a server runs.</span>
    {:else}
      {#each logs as line}
        <div class="log-line">{line}</div>
      {/each}
    {/if}
  </div>
</div>

<style>
  .devserver-panel {
    display: flex;
    flex-direction: column;
    height: 100%;
    background: var(--bg-surface);
  }

  .devserver-header {
    display: flex;
    justify-content: space-between;
    align-items: center;
    padding: 8px 12px;
    background: var(--bg-panel);
    border-bottom: 1px solid var(--border-subtle);
    font-size: 11px;
    font-weight: 600;
    color: var(--text-faint);
  }

  .btn-refresh {
    font-size: 12px;
    opacity: 0.7;
  }
  .btn-refresh:hover {
    opacity: 1;
  }

  .configs-list {
    padding: 8px;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .empty-hint {
    font-size: 12px;
    color: var(--text-faint);
    padding: 8px 4px;
  }

  .status-error {
    color: var(--red);
    font-size: 12px;
    overflow-wrap: anywhere;
  }

  button:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }

  .config-card {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 8px 10px;
    background: var(--bg-panel);
    border: 1px solid var(--border-subtle);
    border-radius: 6px;
    transition: border-color 0.15s;
  }

  .config-card.running {
    border-color: var(--green);
  }

  .card-info {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .cfg-name {
    font-weight: 600;
    font-size: 12.5px;
    color: var(--text-main);
  }

  .cfg-cmd {
    font-family: var(--font-mono);
    font-size: 11px;
    color: var(--text-muted);
  }

  .card-actions {
    display: flex;
    align-items: center;
    gap: 6px;
  }

  .btn-start {
    padding: 4px 10px;
    background: var(--accent);
    color: white;
    border-radius: 4px;
    font-weight: 500;
    font-size: 12px;
  }

  .btn-stop {
    padding: 4px 10px;
    background: var(--red);
    color: white;
    border-radius: 4px;
    font-weight: 500;
    font-size: 12px;
  }

  .btn-preview {
    padding: 4px 10px;
    background: var(--green);
    color: white;
    border-radius: 4px;
    font-weight: 500;
    font-size: 12px;
  }

  .logs-header {
    display: flex;
    justify-content: space-between;
    align-items: center;
    padding: 6px 12px;
    background: var(--bg-panel);
    border-top: 1px solid var(--border-subtle);
    border-bottom: 1px solid var(--border-subtle);
    font-size: 11px;
    color: var(--text-faint);
    font-weight: 600;
  }

  .btn-clear {
    font-size: 10px;
    opacity: 0.6;
  }

  .logs-viewport {
    flex: 1;
    overflow-y: auto;
    padding: 8px 12px;
    background: #090b0e;
    font-family: var(--font-mono);
    font-size: 11px;
    line-height: 1.4;
    color: #cbd5e1;
  }

  .logs-empty {
    color: var(--text-faint);
    font-style: italic;
  }

  .log-line {
    white-space: pre-wrap;
    word-break: break-all;
  }
</style>
