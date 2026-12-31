<script lang="ts">
  import { onMount } from 'svelte';
  import { SvelteSet } from 'svelte/reactivity';
  import { api } from '../lib/api';
  import type { CraftActiveTool, CraftInfo } from '../lib/types';

  let {
    workspacePath = '',
    onSendPrompt,
  }: {
    workspacePath: string;
    onSendPrompt: (prompt: string) => void;
  } = $props();

  let craftInfo = $state<CraftInfo | null>(null);
  let isChecking = $state(false);

  let targetUrl = $state('');

  // Preset study targets (Wonder reverse-engineering). Local installer and
  // archive paths are per-machine; only the public URLs are hardcoded.
  const WONDER_TARGETS = [
    { label: 'wonder.design', value: 'https://wonder.design/' },
    { label: 'app.wonder.so', value: 'https://app.wonder.so/' },
  ];
  let rebuildRequest = $state('Recreate this website');
  let customTool = $state('core_target_triage');
  let customArgs = $state('');

  let logs = $state<string[]>([]);
  let runningTools = $state<CraftActiveTool[]>([]);
  const stopping = new SvelteSet<string>();
  let statusError = $state('');
  let logContainer: HTMLDivElement;
  let disposed = false;
  let snapshotVersion = 0;

  async function refreshInfo() {
    isChecking = true;
    try {
      craftInfo = await api.detectCraftAnything();
    } catch (error) {
      statusError = `Could not detect Craft: ${error}`;
    } finally {
      isChecking = false;
    }
  }

  async function refreshRuns() {
    const version = ++snapshotVersion;
    try {
      const snapshot = await api.getCraftRuntimeSnapshot();
      if (!disposed && version === snapshotVersion) runningTools = snapshot.active_tools;
    } catch (error) {
      if (!disposed && version === snapshotVersion) statusError = `Could not load active runs: ${error}`;
    }
  }

  onMount(() => {
    const unlisten: (() => void)[] = [];
    function track(subscription: Promise<() => void>) {
      return subscription.then((stop) => {
        if (disposed) stop();
        else unlisten.push(stop);
      });
    }
    void refreshInfo();
    const log = track(api.onCraftLog((payload) => {
      logs.push(`[${payload.id}] ${payload.line}`);
      if (logs.length > 800) logs.shift();
      setTimeout(() => {
        if (logContainer) logContainer.scrollTop = logContainer.scrollHeight;
      }, 10);
    }));

    const status = track(api.onCraftStatus((payload) => {
      if (!payload.running) {
        logs.push(
          `[${payload.id}] ${payload.tool} finished (exit ${payload.exit_code ?? 'killed'})`
        );
      }
      void refreshRuns();
    }));
    void Promise.allSettled([log, status]).then(() => {
      if (!disposed) void refreshRuns();
    });
    const poll = setInterval(() => void refreshRuns(), 1000);
    return () => {
      disposed = true;
      clearInterval(poll);
      for (const stop of unlisten) stop();
    };
  });

  async function stopTool(id: string) {
    stopping.add(id);
    statusError = '';
    try {
      await api.craftToolStop(id);
    } catch (error) {
      statusError = `Could not stop Craft tool: ${error}`;
    } finally {
      if (!disposed) await refreshRuns();
      stopping.delete(id);
    }
  }

  async function runTool(tool: string, args: string[]) {
    if (!craftInfo?.installed) return;
    const id = `craft-${crypto.randomUUID()}`;
    logs.push(`>>> ${tool} ${args.join(' ')}`);
    try {
      await api.craftToolRun(id, workspacePath, tool, args);
    } catch (e) {
      logs.push(`>>> Error: ${e}`);
    } finally {
      if (!disposed) void refreshRuns();
    }
  }

  function triage() {
    if (!targetUrl.trim()) return;
    runTool('core_target_triage', [targetUrl.trim()]);
  }

  function captureSite() {
    if (!targetUrl.trim()) return;
    runTool('web_site_capture', [targetUrl.trim()]);
  }

  function screenshot() {
    if (!targetUrl.trim()) return;
    runTool('web_page_screenshot_take', [targetUrl.trim()]);
  }

  function rebuild() {
    if (!targetUrl.trim()) return;
    runTool('rebuild', [targetUrl.trim(), rebuildRequest.trim() || 'Recreate this website']);
  }

  function runCustom() {
    const args = customArgs
      .split(/\s+/)
      .map((a) => a.trim())
      .filter(Boolean);
    runTool(customTool.trim(), args);
  }

  function askAgentAboutTarget() {
    if (!targetUrl.trim()) return;
    onSendPrompt(
      `Study the target at ${targetUrl.trim()} using the craft-anything MCP tools (core_target_triage, web_site_capture, web_page_show). Summarize how it is built (framework, layout, styles) and propose a rebuild plan.`
    );
  }
</script>

<div class="craft-panel">
  <div class="panel-header">
    <div class="title-row">
      <span class="icon">🔬</span>
      <span class="title">CRAFT RE ENGINE</span>
    </div>
    <button class="btn-refresh" onclick={refreshInfo} disabled={isChecking} title="Re-detect">🔄</button>
  </div>

  <!-- Detection card -->
  <div class="detect-card" class:ok={craftInfo?.installed} class:missing={!craftInfo?.installed}>
    {#if craftInfo === null}
      <span class="detect-text">Detecting craft-anything-cli…</span>
    {:else if craftInfo.installed}
      <span class="detect-text">✓ craft-anything {craftInfo.version ?? ''} — 320 RE tools available</span>
      <span class="detect-hint">Also attached to Claude Code runs as MCP.</span>
    {:else}
      <span class="detect-text">✕ craft-anything-cli not installed</span>
      <span class="detect-hint">
        Install: <code>git clone github.com/storytold/craft-anything && cargo install --path apps/craft-anything-cli</code>
      </span>
    {/if}
  </div>

  {#if craftInfo?.installed}
    <!-- Target input -->
    <div class="target-row">
      <label for="craft-target">Target (URL / file / app):</label>
      <input
        id="craft-target"
        type="text"
        bind:value={targetUrl}
        placeholder="https://example.com"
      />
      <div class="preset-row">
        <span class="preset-label">Wonder presets:</span>
        {#each WONDER_TARGETS as t}
          <button
            class="preset-chip"
            class:active={targetUrl === t.value}
            onclick={() => (targetUrl = t.value)}
          >{t.label}</button>
        {/each}
      </div>
    </div>

    <!-- Quick actions -->
    <div class="quick-grid">
      <button class="qa-btn" onclick={triage} disabled={!targetUrl.trim()}>🔍 What is this?</button>
      <button class="qa-btn" onclick={captureSite} disabled={!targetUrl.trim()}>📸 Capture site</button>
      <button class="qa-btn" onclick={screenshot} disabled={!targetUrl.trim()}>🖼 Screenshot</button>
      <button class="qa-btn" onclick={askAgentAboutTarget} disabled={!targetUrl.trim()}>🤖 Ask agent</button>
    </div>

    <!-- Rebuild -->
    <div class="rebuild-box">
      <label for="craft-request">Rebuild request:</label>
      <input id="craft-request" type="text" bind:value={rebuildRequest} />
      <button class="btn-rebuild" onclick={rebuild} disabled={!targetUrl.trim()}>
        🔨 Rebuild (Study → Build → Check → Ready)
      </button>
    </div>

    <!-- Custom tool -->
    <div class="custom-box">
      <label for="craft-tool">Custom tool:</label>
      <div class="custom-row">
        <input id="craft-tool" type="text" bind:value={customTool} placeholder="core_target_triage" />
        <input type="text" bind:value={customArgs} placeholder="args (space separated)" />
        <button class="btn-run" onclick={runCustom}>Run</button>
      </div>
    </div>

  {/if}
  {#if statusError}
    <div role="alert" class="log-line">{statusError}</div>
  {/if}
  {#if runningTools.length}
    <div class="active-runs">
      {#each runningTools as run (run.id)}
        <div class="run-chip">
          <span class="pulse" aria-hidden="true">●</span>
          <span class="run-identity">
            <strong>{run.tool}</strong>
            <span>{run.workspace}</span>
            <span>{run.id}</span>
          </span>
          <button class="btn-stop" title="Stop {run.tool} in {run.workspace} ({run.id})"
            aria-label="Stop {run.tool} in {run.workspace} ({run.id})"
            disabled={!run.stoppable || stopping.has(run.id)} onclick={() => stopTool(run.id)}>⏹</button>
        </div>
      {/each}
    </div>
  {/if}

  <!-- Logs -->
  <div class="logs-header">
    <span>ENGINE LOGS</span>
    {#if logs.length > 0}
      <button class="btn-clear" onclick={() => (logs = [])}>Clear</button>
    {/if}
  </div>

  <div class="logs-viewport" bind:this={logContainer}>
    {#if logs.length === 0}
      <span class="logs-empty">Run a tool above; output streams here.</span>
    {:else}
      {#each logs as line}
        <div class="log-line">{line}</div>
      {/each}
    {/if}
  </div>
</div>

<style>
  .craft-panel {
    display: flex;
    flex-direction: column;
    height: 100%;
    background: var(--bg-surface);
  }

  .panel-header {
    display: flex;
    justify-content: space-between;
    align-items: center;
    padding: 8px 12px;
    background: var(--bg-panel);
    border-bottom: 1px solid var(--border-subtle);
  }

  .title-row {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: 11px;
    font-weight: 600;
    color: var(--text-faint);
  }

  .btn-refresh {
    font-size: 12px;
    opacity: 0.7;
  }

  .detect-card {
    margin: 8px 10px;
    padding: 8px 10px;
    border-radius: 6px;
    display: flex;
    flex-direction: column;
    gap: 2px;
    border: 1px solid var(--border-subtle);
    background: var(--bg-panel);
  }

  .detect-card.ok {
    border-color: var(--green);
  }

  .detect-card.missing {
    border-color: var(--amber);
  }

  .detect-text {
    font-size: 12px;
    color: var(--text-main);
    font-weight: 500;
  }

  .detect-hint {
    font-size: 10.5px;
    color: var(--text-muted);
  }

  .detect-hint code {
    font-family: var(--font-mono);
    font-size: 10px;
    color: var(--accent);
    word-break: break-all;
  }

  .target-row {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 0 10px 6px;
  }

  .target-row label {
    font-size: 11px;
    color: var(--text-muted);
  }

  .target-row input {
    padding: 4px 8px;
    font-size: 12px;
  }

  .preset-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px;
  }

  .preset-label {
    font-size: 10px;
    color: var(--text-faint);
  }

  .preset-chip {
    font-size: 10px;
    padding: 2px 7px;
    border-radius: 10px;
    background: var(--bg-panel);
    border: 1px solid var(--border-subtle);
    color: var(--text-muted);
  }

  .preset-chip.active {
    border-color: var(--accent);
    color: var(--accent);
    background: var(--accent-faint);
  }

  .quick-grid {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 5px;
    padding: 0 10px 8px;
  }

  .qa-btn {
    padding: 6px 8px;
    background: var(--bg-panel);
    border: 1px solid var(--border-subtle);
    border-radius: 6px;
    color: var(--text-main);
    font-size: 11.5px;
    text-align: left;
  }

  .qa-btn:hover:not(:disabled) {
    border-color: var(--accent);
  }

  .qa-btn:disabled {
    opacity: 0.45;
  }

  .rebuild-box {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 0 10px 8px;
  }

  .rebuild-box label {
    font-size: 11px;
    color: var(--text-muted);
  }

  .rebuild-box input {
    padding: 4px 8px;
    font-size: 12px;
  }

  .btn-rebuild {
    padding: 6px 10px;
    background: var(--accent);
    color: white;
    border-radius: 4px;
    font-size: 11.5px;
    font-weight: 600;
  }

  .btn-rebuild:disabled {
    opacity: 0.45;
  }

  .custom-box {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 0 10px 8px;
  }

  .custom-box label {
    font-size: 11px;
    color: var(--text-muted);
  }

  .custom-row {
    display: flex;
    gap: 4px;
  }

  .custom-row input {
    flex: 1;
    min-width: 0;
    padding: 4px 8px;
    font-size: 11px;
    font-family: var(--font-mono);
  }

  .btn-run {
    padding: 4px 10px;
    background: var(--bg-hover);
    border: 1px solid var(--border-strong);
    border-radius: 4px;
    font-size: 11px;
  }

  .active-runs {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
    padding: 0 10px 8px;
  }

  .run-chip {
    display: flex;
    align-items: center;
    gap: 6px;
    max-width: 100%;
    padding: 3px 8px;
    background: var(--accent-faint);
    border: 1px solid var(--accent);
    border-radius: 12px;
    font-size: 10.5px;
    font-family: var(--font-mono);
  }

  .run-identity {
    display: grid;
    min-width: 0;
    overflow-wrap: anywhere;
  }

  .pulse {
    color: var(--green);
    animation: pulse 1s infinite;
  }

  @keyframes pulse {
    0%, 100% { opacity: 1; }
    50% { opacity: 0.3; }
  }

  .btn-stop {
    font-size: 10px;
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
