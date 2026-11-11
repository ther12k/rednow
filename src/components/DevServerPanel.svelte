<script lang="ts">
  import { onMount, onDestroy } from 'svelte';
  import { api } from '../lib/api';
  import type { DevServerConfig, DevServerStatusEvent } from '../lib/types';

  let {
    workspacePath = '',
    onPreviewUrl,
  }: {
    workspacePath: string;
    onPreviewUrl?: (url: string) => void;
  } = $props();

  let configs = $state<DevServerConfig[]>([]);
  let runningServers = $state<Record<string, { port: number }>>({});
  let logs = $state<string[]>([]);
  let unlistenLog: (() => void) | null = null;
  let unlistenStatus: (() => void) | null = null;
  let logContainer: HTMLDivElement;

  async function refreshConfigs() {
    if (!workspacePath) return;
    try {
      configs = await api.detectDevServers(workspacePath);
    } catch (e) {
      console.error('Failed to detect dev servers:', e);
    }
  }

  onMount(async () => {
    refreshConfigs();

    // Rehydrate buffered backend logs so switching tabs doesn't lose output
    try {
      const detected = await api.detectDevServers(workspacePath);
      for (const cfg of detected) {
        const buffered = await api.getDevServerLogs(cfg.label);
        if (buffered.length > 0 && logs.length === 0) {
          logs.push(`>>> replaying ${buffered.length} buffered lines from ${cfg.label}`);
          logs.push(...buffered.slice(-300));
        }
      }
    } catch {
      /* backend buffer empty or unavailable */
    }

    unlistenLog = await api.onDevServerLog((payload) => {
      logs.push(payload.line);
      if (logs.length > 500) logs.shift();
      setTimeout(() => {
        if (logContainer) logContainer.scrollTop = logContainer.scrollHeight;
      }, 10);
    });

    unlistenStatus = await api.onDevServerStatus((payload) => {
      if (payload.running) {
        runningServers[payload.id] = { port: payload.port };
      } else {
        delete runningServers[payload.id];
      }
    });
  });

  onDestroy(() => {
    if (unlistenLog) unlistenLog();
    if (unlistenStatus) unlistenStatus();
  });

  $effect(() => {
    if (workspacePath) {
      refreshConfigs();
    }
  });

  async function startServer(cfg: DevServerConfig) {
    const id = cfg.label;
    logs.push(`>>> Starting ${cfg.label} on port ${cfg.port}...`);
    try {
      await api.startDevServer(id, workspacePath, cfg.command, cfg.port);
    } catch (e) {
      logs.push(`>>> Error starting server: ${e}`);
    }
  }

  async function stopServer(cfg: DevServerConfig) {
    const id = cfg.label;
    try {
      await api.stopDevServer(id);
      logs.push(`>>> Stopped ${cfg.label}`);
    } catch (e) {
      logs.push(`>>> Error stopping server: ${e}`);
    }
  }

  function openPreview(port: number) {
    const url = `http://localhost:${port}`;
    if (onPreviewUrl) {
      onPreviewUrl(url);
    } else {
      api.openExternalUrl(url).catch((err) => {
        console.error('Failed to open external preview:', err);
      });
    }
  }
</script>

<div class="devserver-panel">
  <div class="devserver-header">
    <span class="title">🚀 DEV SERVERS & LIVE PREVIEW</span>
    <button class="btn-refresh" onclick={refreshConfigs} title="Re-detect servers">🔄</button>
  </div>

  <div class="configs-list">
    {#if configs.length === 0}
      <div class="empty-hint">
        No standard dev scripts detected in package.json, manage.py, or go.mod.
      </div>
    {:else}
      {#each configs as cfg}
        {@const isRunning = !!runningServers[cfg.label]}
        <div class="config-card" class:running={isRunning}>
          <div class="card-info">
            <span class="cfg-name">{cfg.label}</span>
            <span class="cfg-cmd">{cfg.command} (port {cfg.port})</span>
          </div>

          <div class="card-actions">
            {#if isRunning}
              <button class="btn-preview" onclick={() => openPreview(cfg.port)}>
                🌐 Preview (:{cfg.port})
              </button>
              <button class="btn-stop" onclick={() => stopServer(cfg)}>
                ⏹ Stop
              </button>
            {:else}
              <button class="btn-start" onclick={() => startServer(cfg)}>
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
      <button class="btn-clear" onclick={() => logs = []}>Clear</button>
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
