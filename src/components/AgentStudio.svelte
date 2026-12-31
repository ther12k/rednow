<script lang="ts" module>
  import { SvelteMap } from 'svelte/reactivity';

  // Keep unsent/rejected drafts across panel remounts. Run transcripts remain
  // backend-owned; these maps only cover the brief invoke-before-accept window.
  const promptDrafts = new Map<string, string>();
  const unboundDrafts = new Map<string, string>();
  const queuedDrafts = new SvelteMap<string, string>();
  const startErrors = new Map<string, string>();
  const pendingSubmissions = new Set<string>();
  const submissionEvent = 'rednow:agent-submission-changed';

  export function hasPendingOrUnsentDrafts(): boolean {
    return pendingSubmissions.size > 0 || queuedDrafts.size > 0 ||
      [...promptDrafts.values(), ...unboundDrafts.values()].some((draft) => draft.trim().length > 0);
  }
  export function queueAgentDraft(workspace: string, text: string) {
    const previous = queuedDrafts.get(workspace);
    queuedDrafts.set(workspace, previous ? `${previous}\n\n${text}` : text);
  }

  function notifySubmissionChange(conversationId: string) {
    window.dispatchEvent(new CustomEvent(submissionEvent, { detail: conversationId }));
  }
</script>

<script lang="ts">
  import { onMount, tick, untrack } from 'svelte';
  import { api } from '../lib/api';
  import { agentProviderNotice } from '../lib/agentProvider';
  import type { AgentMessage, AgentProviderInfo, AgentModelInfo, AgentRunSnapshot, AgentRuntimeSnapshot, DbConversation, DbMessage, DbMessagePage } from '../lib/types';

  let { workspacePath = '' }: { workspacePath: string } = $props();

  type StudioMessage = AgentMessage & { runStatus?: string | null; runProvider?: string | null };
  let providers = $state<AgentProviderInfo[]>([
    { name: 'Rednow Assistant', installed: true, path: 'builtin', version: null, unavailable_reason: null },
  ]);
  let selectedProvider = $state('Rednow Assistant');
  let providersReady = $state(false);
  let models = $state<AgentModelInfo[]>([]);
  let selectedModel = $state('');
  const providerModels = $derived(models.filter((m) => m.provider === selectedProvider));

  let conversations = $state<DbConversation[]>([]);
  let activeConversationId = $state<string | null>(null);
  let conversationWorkspace = $state('');
  let messages = $state<StudioMessage[]>([]);
  let latestBefore = $state<number | null>(null);
  let olderPage = $state<DbMessagePage | null>(null);
  let loadingOlder = $state(false);
  let historyError = $state('');
  const shownMessages = $derived(olderPage ? olderPage.messages.map(toStudioMessage) : messages);
  let inputPrompt = $state('');
  let activeRun = $state<AgentRunSnapshot | null>(null);
  let unsavedRuns = $state<AgentRunSnapshot[]>([]);
  let isSubmitting = $state(pendingSubmissions.size > 0);
  let initialized = $state(false);
  let runtimeKnown = $state(false);
  let loadingConversations = $state(false);
  let creatingWorkspace = $state<string | null>(null);
  let syncNotice = $state<string | null>(null);
  let conversationNotice = $state<string | null>(null);
  let runNotice = $state<string | null>(null);
  let approvalNotice = $state<string | null>(null);
  let hiddenApprovalId = $state<string | null>(null);
  let stoppingRunId = $state<string | null>(null);

  const currentRun = $derived(
    activeRun && activeRun.workspace === workspacePath && activeRun.conversation_id === activeConversationId
      ? activeRun : null
  );
  const isRunning = $derived(activeRun !== null || isSubmitting);
  const providerNotice = $derived(
    activeRun || (runtimeKnown && !isSubmitting) ? agentProviderNotice(activeRun, selectedProvider) : null
  );
  const inputDisabled = $derived(
    isRunning || !initialized || !runtimeKnown || !providersReady || loadingConversations ||
    creatingWorkspace === workspacePath || !activeConversationId
  );
  const pendingApproval = $derived(
    currentRun?.pending_approval?.request_id === hiddenApprovalId ? null : currentRun?.pending_approval ?? null
  );
  const planSteps = $derived(currentRun?.plan_steps ?? []);
  const hasUnsavedOutput = $derived(
    !!activeRun?.persistence_error || unsavedRuns.some((run) => run.persistence_error)
  );

  let disposed = false;
  let listenersHealthy = true;
  let unlisteners: (() => void)[] = [];
  let pollTimer: ReturnType<typeof setInterval> | undefined;
  let refreshTimer: ReturnType<typeof setTimeout> | undefined;
  let refreshing = false;
  let refreshRequested = false;
  let workspaceEpoch = 0;
  let viewEpoch = 0;
  let creationEpoch = 0;
  let chatScrollElement: HTMLDivElement;
  let latestMessages: DbMessage[] = [];
  let needsLatest = true;
  let lastRunStamp = '';
  let liveOutput: { runId: string; offset: number; text: string } | null = null;

  function uniqueId(prefix: string) {
    const suffix = globalThis.crypto?.randomUUID?.() ?? `${Date.now()}-${Math.random().toString(36).slice(2)}`;
    return `${prefix}-${suffix}`;
  }

  function setDraft(value: string) {
    inputPrompt = value;
    if (activeConversationId) promptDrafts.set(activeConversationId, value);
    else if (value) unboundDrafts.set(workspacePath, value);
    else unboundDrafts.delete(workspacePath);
  }

  function welcomeMessage(): StudioMessage {
    return {
      id: 'welcome',
      sender: 'system',
      content: 'Choose Claude Code for live turns or Rednow Assistant for simulated turns.',
      timestamp: new Date(),
    };
  }

  function scrollToBottom() {
    setTimeout(() => {
      if (!disposed && chatScrollElement) chatScrollElement.scrollTop = chatScrollElement.scrollHeight;
    }, 20);
  }

  // Stream events notify the panel to fetch a byte delta. History is fetched
  // only when the view changes or a run starts/settles.
  function requestRefresh(immediate = false) {
    if (disposed || !initialized) return;
    refreshRequested = true;
    if (refreshing) return;
    if (refreshTimer !== undefined) {
      if (!immediate) return;
      clearTimeout(refreshTimer);
    }
    refreshTimer = setTimeout(() => void refreshView(), immediate ? 0 : 60);
  }

  function toStudioMessage(m: DbMessage): StudioMessage {
    return {
      id: m.id,
      sender: m.sender as 'user' | 'agent' | 'system',
      content: m.content,
      timestamp: new Date(m.created_at),
      runStatus: m.run_status,
      runProvider: m.run_provider,
    };
  }

  function visibleRuns(runtime: AgentRuntimeSnapshot, conversationId: string) {
    const snapshots = [...runtime.unsaved, ...(runtime.active ? [runtime.active] : [])];
    return snapshots.filter((item) => item.conversation_id === conversationId && item.workspace === workspacePath);
  }

  function mergeMessages(dbMessages: DbMessage[], runs: AgentRunSnapshot[], activeId?: string): StudioMessage[] {
    const merged = dbMessages.map(toStudioMessage);
    for (const run of runs) {
      let message = merged.find((item) => item.id === run.agent_message_id);
      if (!message) {
        message = { id: run.agent_message_id, sender: 'agent', content: '', timestamp: new Date() };
        merged.push(message);
      }
      // DB and runtime reads can straddle a chunk. Output is append-only, so
      // never replace a newer persisted transcript with an older snapshot.
      const output = liveOutput?.runId === run.run_id ? liveOutput.text : run.content;
      if (output.length >= message.content.length) message.content = output;
      message.runStatus = run.status;
      message.runProvider = run.provider;
      message.isStreaming = activeId === run.run_id && run.status === 'running';
    }
    return merged.length ? merged : [welcomeMessage()];
  }

  async function refreshView() {
    refreshTimer = undefined;
    if (refreshing || disposed) return;
    refreshing = true;
    while (refreshRequested && !disposed) {
      refreshRequested = false;
      const workspace = workspacePath;
      const conversationId = activeConversationId;
      const workspaceVersion = workspaceEpoch;
      const viewVersion = viewEpoch;
      const current = () => !disposed && workspaceVersion === workspaceEpoch && viewVersion === viewEpoch &&
        workspace === workspacePath && conversationId === activeConversationId;
      try {
        const runtime = await api.getAgentRuntimeState(conversationId ? {
          conversation_id: conversationId,
          run_id: liveOutput?.runId ?? null,
          byte_offset: liveOutput?.offset ?? 0,
        } : undefined);
        if (!current()) continue;
        activeRun = runtime.active;
        unsavedRuns = runtime.unsaved;
        runtimeKnown = true;
        if (!conversationId) continue;
        const runs = visibleRuns(runtime, conversationId);
        const streamed = runs.find((run) => run.run_id === runtime.active?.run_id) ??
          runs.find((run) => run.run_id === liveOutput?.runId);
        if (streamed) {
          const previous = liveOutput?.runId === streamed.run_id && liveOutput.offset === streamed.output_start
            ? liveOutput.text : '';
          liveOutput = { runId: streamed.run_id, offset: streamed.output_end, text: previous + streamed.content };
        }
        const runStamp = runs.map((run) => `${run.run_id}:${run.status}:${run.persistence_error}`).join(',');
        if (runStamp !== lastRunStamp) {
          lastRunStamp = runStamp;
          needsLatest = true;
        }
        const stickToBottom = !chatScrollElement ||
          chatScrollElement.scrollHeight - chatScrollElement.scrollTop - chatScrollElement.clientHeight < 80;
        if (needsLatest) {
          needsLatest = false;
          try {
            const page = await api.getMessages(conversationId);
            if (!current()) continue;
            latestMessages = page.messages;
            latestBefore = page.before;
          } catch {
            if (!current()) continue;
            needsLatest = true;
            syncNotice = 'Unable to load saved messages. Retrying; keep Rednow open if output is unsaved.';
            if (runs.length) messages = mergeMessages(latestMessages, runs, runtime.active?.run_id);
            continue;
          }
        }
        syncNotice = null;
        messages = mergeMessages(latestMessages, runs, runtime.active?.run_id);
        if (stickToBottom && !olderPage) scrollToBottom();
      } catch {
        if (!current()) continue;
        runtimeKnown = false;
        syncNotice = 'Unable to synchronize agent state. Retrying; keep Rednow open if output is unsaved.';
      }
    }
    refreshing = false;
  }

  function resetHistory() {
    messages = [];
    latestMessages = [];
    latestBefore = null;
    olderPage = null;
    loadingOlder = false;
    historyError = '';
    needsLatest = true;
    lastRunStamp = '';
    liveOutput = null;
  }

  async function loadOlder() {
    const conversationId = activeConversationId;
    const version = viewEpoch;
    const before = olderPage ? olderPage.before : latestBefore;
    if (!conversationId || before === null || loadingOlder) return;
    loadingOlder = true;
    historyError = '';
    try {
      const page = await api.getMessages(conversationId, before);
      if (!disposed && version === viewEpoch) {
        olderPage = page;
        await tick();
        if (!disposed && version === viewEpoch && chatScrollElement) chatScrollElement.scrollTop = 0;
      }
    } catch {
      if (!disposed && version === viewEpoch) historyError = 'Could not load older messages.';
    } finally {
      if (!disposed && version === viewEpoch) loadingOlder = false;
    }
  }

  function showLatest() {
    olderPage = null;
    historyError = '';
    scrollToBottom();
  }

  function selectConversation(convId: string) {
    if (activeConversationId) promptDrafts.set(activeConversationId, inputPrompt);
    viewEpoch++;
    activeConversationId = convId;
    conversationWorkspace = workspacePath;
    inputPrompt = unboundDrafts.get(workspacePath) ?? promptDrafts.get(convId) ?? '';
    unboundDrafts.delete(workspacePath);
    promptDrafts.set(convId, inputPrompt);
    resetHistory();
    approvalNotice = null;
    hiddenApprovalId = null;
    runNotice = startErrors.get(convId) ?? null;
    requestRefresh(true);
  }

  async function startNewConversation() {
    const workspace = workspacePath;
    const workspaceVersion = workspaceEpoch;
    if (!workspace || creatingWorkspace === workspace) return;
    const creationVersion = ++creationEpoch;
    creatingWorkspace = workspace;
    try {
      const newConv = await api.createConversation(
        uniqueId('conv'), workspace, `Chat ${conversations.length + 1}`, selectedProvider
      );
      if (disposed || workspace !== workspacePath || workspaceVersion !== workspaceEpoch) return;
      conversations = [newConv, ...conversations];
      conversationNotice = null;
      selectConversation(newConv.id);
    } catch {
      if (!disposed && workspace === workspacePath && workspaceVersion === workspaceEpoch) {
        conversationNotice = 'Could not create a conversation. Try New Chat again.';
      }
    } finally {
      if (creationVersion === creationEpoch) creatingWorkspace = null;
    }
  }

  async function loadConversations(workspace: string) {
    if (activeConversationId) promptDrafts.set(activeConversationId, inputPrompt);
    const workspaceVersion = ++workspaceEpoch;
    viewEpoch++;
    activeConversationId = null;
    conversationWorkspace = '';
    inputPrompt = '';
    conversations = [];
    resetHistory();
    approvalNotice = null;
    conversationNotice = null;
    runNotice = null;
    loadingConversations = !!workspace;
    requestRefresh(true);
    if (!workspace) return;
    try {
      const list = await api.listConversations(workspace);
      if (disposed || workspace !== workspacePath || workspaceVersion !== workspaceEpoch) return;
      conversations = list;
      if (list.length) selectConversation(list[0].id);
      else await startNewConversation();
    } catch {
      if (!disposed && workspace === workspacePath && workspaceVersion === workspaceEpoch) {
        conversationNotice = 'Could not load conversations for this workspace.';
      }
    } finally {
      if (workspaceVersion === workspaceEpoch) loadingConversations = false;
    }
  }

  onMount(() => {
    disposed = false;
    const onSubmissionChange = (event: Event) => {
      isSubmitting = pendingSubmissions.size > 0;
      const conversationId = (event as CustomEvent<string>).detail;
      if (conversationId === activeConversationId && startErrors.has(conversationId)) {
        inputPrompt = promptDrafts.get(conversationId) ?? inputPrompt;
        runNotice = startErrors.get(conversationId) ?? null;
      }
      if (conversationId === activeConversationId && !isSubmitting) needsLatest = true;
      requestRefresh(true);
    };
    window.addEventListener(submissionEvent, onSubmissionChange);
    const track = (subscription: Promise<() => void>) => subscription.then((unlisten) => {
      if (disposed) unlisten();
      else unlisteners.push(unlisten);
    });
    void Promise.allSettled([
      track(api.onAgentStream((payload) => {
        if (payload.is_done) {
          if (payload.conversation_id === activeConversationId) needsLatest = true;
          api.showSystemNotification('Rednow', 'Agent run finished').catch(() => {});
        }
        requestRefresh();
      })),
      track(api.onApprovalRequest(() => requestRefresh())),
      track(api.onAgentPlan(() => requestRefresh())),
    ]).then((results) => {
      if (disposed) return;
      listenersHealthy = results.every((result) => result.status === 'fulfilled');
      initialized = true;
      requestRefresh(true);
    });

    // Poll while a run is active (or subscriptions failed) to close event/read
    // ordering gaps, including completion immediately before the slot clears.
    pollTimer = setInterval(() => {
      if (activeRun || unsavedRuns.length || !listenersHealthy || !runtimeKnown || syncNotice) requestRefresh();
    }, 1000);

    void api.detectProviders().then((detected) => {
      if (disposed) return;
      providers = [providers[0], ...detected];
    }).catch(() => {}).finally(() => { if (!disposed) providersReady = true; });
    void (async () => {
      try {
        const catalog = await api.listAgentModels();
        const saved = await api.getSetting('agent.model');
        if (!disposed) {
          models = catalog;
          if (saved) selectedModel = saved;
        }
      } catch { /* model picker stays hidden */ }
    })();

    return () => {
      if (activeConversationId) promptDrafts.set(activeConversationId, inputPrompt);
      disposed = true;
      window.removeEventListener(submissionEvent, onSubmissionChange);
      if (pollTimer !== undefined) clearInterval(pollTimer);
      if (refreshTimer !== undefined) clearTimeout(refreshTimer);
      for (const unlisten of unlisteners) unlisten();
      unlisteners = [];
    };
  });

  $effect(() => {
    const workspace = workspacePath;
    if (initialized) untrack(() => { void loadConversations(workspace); });
  });

  $effect(() => {
    const workspace = workspacePath;
    const queued = queuedDrafts.get(workspace);
    // Wait for a workspace-bound conversation and for any rejected submission
    // to restore its draft before appending. No agent run starts here.
    if (!queued || !activeConversationId || conversationWorkspace !== workspace || isSubmitting) return;
    untrack(() => {
      setDraft(inputPrompt.trim() ? `${inputPrompt}\n\n${queued}` : queued);
      queuedDrafts.delete(workspace);
    });
  });

  $effect(() => {
    if (providerModels.length > 0 && !providerModels.some((m) => m.id === selectedModel)) {
      selectedModel = (providerModels.find((m) => m.is_default) || providerModels[0]).id;
    }
  });

  async function submitPrompt() {
    const draft = inputPrompt;
    const text = draft.trim();
    const conversationId = activeConversationId;
    const workspace = workspacePath;
    if (!text || inputDisabled || !conversationId) return;
    const runId = uniqueId('run');
    showLatest();
    pendingSubmissions.add(runId);
    promptDrafts.set(conversationId, '');
    startErrors.delete(conversationId);
    inputPrompt = '';
    runNotice = null;
    hiddenApprovalId = null;
    notifySubmissionChange(conversationId);
    try {
      await api.runAgentPrompt(
        runId, conversationId, workspace, text, selectedProvider, selectedModel || undefined
      );
    } catch (error) {
      promptDrafts.set(conversationId, draft);
      startErrors.set(conversationId, `Could not start the agent run: ${error}`);
      if (!disposed && conversationId !== activeConversationId) {
        runNotice = 'A run in another conversation could not start. Return to that chat to retry.';
      }
    } finally {
      pendingSubmissions.delete(runId);
      notifySubmissionChange(conversationId);
      requestRefresh(true);
    }
  }

  async function cancelRun(run: AgentRunSnapshot) {
    if (run.status !== 'running' || run.cancel_requested || stoppingRunId === run.run_id) return;
    stoppingRunId = run.run_id;
    try {
      await api.cancelAgent(run.run_id);
    } catch (error) {
      if (!disposed && activeRun?.run_id === run.run_id) runNotice = `Could not stop the run: ${error}`;
    } finally {
      if (stoppingRunId === run.run_id) stoppingRunId = null;
      requestRefresh(true);
    }
  }

  async function respondToApproval(allowed: boolean, remember: boolean) {
    const request = pendingApproval;
    if (!request) return;
    hiddenApprovalId = request.request_id;
    approvalNotice = null;
    try {
      await api.respondApproval(request.request_id, allowed, remember);
    } catch (error) {
      if (!disposed && currentRun?.run_id === request.run_id) {
        hiddenApprovalId = null;
        approvalNotice = remember && allowed
          ? `The decision may have been applied, but its "always" policy could not be saved: ${error}.`
          : `The approval response could not be delivered: ${error}. The agent may still be waiting.`;
      }
    } finally {
      requestRefresh(true);
    }
  }

  function handleKeyDown(e: KeyboardEvent) {
    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault();
      void submitPrompt();
    }
  }
</script>

<div class="agent-studio">
  <!-- Studio Header -->
  <div class="studio-header">
    <div class="header-top">
      <div class="title-section">
        <span class="studio-icon">✨</span>
        <span class="studio-title">Agent Studio</span>
      </div>

      <div class="top-controls">
        <button class="btn-new-chat" onclick={startNewConversation} disabled={!initialized || !workspacePath || loadingConversations || creatingWorkspace === workspacePath} title="Start new conversation thread">
          + New Chat
        </button>
      </div>
    </div>

    <!-- Provider and Thread selection -->
    <div class="header-selectors">
      {#if conversations.length > 1}
        <select class="thread-select" value={activeConversationId ?? ''} onchange={(event) => selectConversation(event.currentTarget.value)}>
          {#each conversations as c}
            <option value={c.id}>{c.title}</option>
          {/each}
        </select>
      {/if}

      {#if activeRun}
        <span class="provider-select">{activeRun.provider}</span>
      {:else}
        <select class="provider-select" bind:value={selectedProvider} disabled={isRunning}>
          {#each providers as p}
            <option value={p.name} disabled={!p.installed || !!p.unavailable_reason}>
              {p.name}{p.unavailable_reason ? ' (unsupported)' : !p.installed ? ' (not installed)' : p.version ? ` (${p.version})` : ' (simulation)'}
            </option>
          {/each}
        </select>
      {/if}

      {#if !activeRun && providerModels.length > 0}
        <select
          class="provider-select model-select"
          bind:value={selectedModel}
          disabled={isRunning}
          onchange={() => api.setSetting('agent.model', selectedModel).catch(() => {})}
          title="Model for Claude Code runs"
        >
          {#each providerModels as m}
            <option value={m.id}>{m.label}</option>
          {/each}
        </select>
      {/if}
    </div>
    {#if providerNotice}
      <div class="provider-note">{providerNotice}</div>
    {/if}
  </div>

  <!-- Messages Scroll Area -->
  <div class="messages-container" bind:this={chatScrollElement}>
    {#if conversationNotice || syncNotice || runNotice}
      <div class="approval-notice" role="alert">{conversationNotice || syncNotice || runNotice}</div>
    {/if}
    {#if queuedDrafts.has(workspacePath)}
      <div class="run-elsewhere" role="status">Draft text queued for this workspace.</div>
    {/if}
    {#if hasUnsavedOutput}
      <div class="approval-notice" role="alert">
        Some agent output could not be saved. Keep Rednow open and copy the output; saving will be retried automatically.
      </div>
    {/if}
    {#if activeRun && !currentRun}
      <div class="run-elsewhere" role="status">
        An agent run is active in {activeRun.workspace === workspacePath ? 'another conversation' : 'another workspace'}.
        {#if activeRun.workspace === workspacePath && conversations.some((conversation) => conversation.id === activeRun?.conversation_id)}
          <button class="btn-reveal" onclick={() => activeRun && selectConversation(activeRun.conversation_id)}>Open running chat</button>
        {/if}
        {#if activeRun.status === 'running'}
          {@const run = activeRun}
          {@const stopping = run.cancel_requested || stoppingRunId === run.run_id}
          <button class="btn-reveal" onclick={() => cancelRun(run)} disabled={stopping}>
            {stopping ? 'Stopping…' : 'Stop run'}
          </button>
        {/if}
      </div>
    {/if}
    {#if latestBefore !== null || olderPage}
      <div class="run-elsewhere">
        {#if (olderPage ? olderPage.before : latestBefore) !== null}
          <button class="btn-reveal" disabled={loadingOlder} onclick={loadOlder}>Older messages</button>
        {/if}
        {#if olderPage}
          <button class="btn-reveal" disabled={loadingOlder} onclick={showLatest}>Latest messages</button>
        {/if}
        {#if historyError}<span role="alert">{historyError}</span>{/if}
      </div>
    {/if}
    {#each shownMessages as msg (msg.id)}
      <div class="message-row {msg.sender}">
        <div class="bubble">
          <div class="bubble-header">
            <span class="sender-name">
              {#if msg.sender === 'user'}
                You
              {:else if msg.sender === 'agent'}
                {msg.runProvider || selectedProvider}
              {:else}
                System
              {/if}
            </span>
            <span class="time">{msg.timestamp.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })}</span>
          </div>

          <div class="bubble-content">
            <pre>{msg.content}</pre>
            {#if msg.isStreaming}
              <span class="cursor-pulse">▋</span>
            {/if}
            {#if msg.sender === 'agent' && msg.runStatus === 'running' && !msg.isStreaming}
              <div class="run-warning">This run was interrupted or may still be active in another Rednow instance.</div>
            {/if}
          </div>
        </div>
      </div>
    {/each}

    <!-- Plan Steps (Study -> Build -> Check -> Ready) -->
    {#if planSteps.length > 0 && currentRun?.status === 'running'}
      <div class="plan-card">
        {#each planSteps as step, i}
          <div class="plan-step {step.state}">
            <span class="step-dot">
              {#if step.state === 'done'}✓{:else if step.state === 'active'}<span class="dot-pulse">●</span>{:else}{i + 1}{/if}
            </span>
            <span class="step-label">{step.label}</span>
          </div>
          {#if i < planSteps.length - 1}
            <div class="step-connector" class:done={step.state === 'done'}></div>
          {/if}
        {/each}
      </div>
    {/if}

    <!-- Interactive Approval Card -->
    {#if approvalNotice}
      <div class="approval-notice" role="alert">
        {approvalNotice}
        <button class="btn-reveal" onclick={() => (approvalNotice = null)}>✕</button>
      </div>
    {/if}

    {#if pendingApproval}
      <div class="approval-card">
        <div class="approval-header">
          <span class="shield-icon">🛡️</span>
          <span class="approval-title">Simulated Approval: {pendingApproval.tool_name}</span>
          <span class="kind-badge">{pendingApproval.kind}</span>
        </div>
        <div class="approval-desc">{pendingApproval.description}</div>
        <div class="approval-workspace">Requested for <code>{pendingApproval.workspace}</code></div>
        <div class="approval-details">{pendingApproval.details}</div>
        <div class="approval-buttons">
          <button class="btn-deny" onclick={() => respondToApproval(false, false)}>
            ✕ Deny
          </button>
          <button class="btn-allow" onclick={() => respondToApproval(true, false)}>
            ✓ Allow Once
          </button>
          <button class="btn-always" onclick={() => respondToApproval(true, true)}>
            Remember for simulation
          </button>
        </div>
      </div>
    {/if}
  </div>

  <!-- Quick Prompts -->
  {#if selectedProvider === 'Claude Code' && messages.length <= 2 && !isRunning && !inputPrompt.trim()}
    <div class="quick-prompts">
      <button onclick={() => { setDraft('Analyze codebase architecture and describe modules.'); submitPrompt(); }}>
        🔍 Analyze codebase
      </button>
      <button onclick={() => { setDraft('Check git status and pending changes in this workspace.'); submitPrompt(); }}>
        🌿 Check git status
      </button>
      <button onclick={() => { setDraft('Create a git worktree for an isolated task.'); submitPrompt(); }}>
        🌱 Create worktree
      </button>
    </div>
  {/if}

  <!-- Prompt Input Footer -->
  <div class="input-bar">
    <textarea
      placeholder={selectedProvider === 'Claude Code' ? 'Ask Claude Code...' : 'Enter a prompt to simulate...'}
      value={inputPrompt}
      oninput={(event) => setDraft(event.currentTarget.value)}
      onkeydown={handleKeyDown}
      rows="2"
      disabled={inputDisabled}
    ></textarea>

    <div class="actions">
      {#if currentRun?.status === 'running'}
        {@const run = currentRun}
        {@const stopping = run.cancel_requested || stoppingRunId === run.run_id}
        <button class="btn-cancel" onclick={() => cancelRun(run)} disabled={stopping}>
          {stopping ? 'Stopping…' : '⏹ Stop'}
        </button>
      {:else}
        <button class="btn-send" onclick={submitPrompt} disabled={inputDisabled || !inputPrompt.trim()}>
          {isSubmitting ? 'Starting…' : activeRun ? 'Agent busy' : '➤ Send'}
        </button>
      {/if}
    </div>
  </div>
</div>

<style>
  .agent-studio {
    display: flex;
    flex-direction: column;
    height: 100%;
    background: var(--bg-surface);
    border-left: 1px solid var(--border-subtle);
  }

  .studio-header {
    display: flex;
    flex-direction: column;
    gap: 8px;
    padding: 10px 14px;
    background: var(--bg-panel);
    border-bottom: 1px solid var(--border-subtle);
  }

  .header-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
  }

  .title-section {
    display: flex;
    align-items: center;
    gap: 8px;
    font-weight: 600;
    font-size: 13.5px;
    color: var(--text-main);
  }

  .studio-icon {
    font-size: 15px;
  }

  .btn-new-chat {
    font-size: 11px;
    padding: 3px 8px;
    background: var(--bg-hover);
    border: 1px solid var(--border-strong);
    border-radius: 4px;
    color: var(--text-main);
  }

  .header-selectors {
    display: flex;
    gap: 6px;
  }

  .provider-note {
    color: var(--text-secondary);
    font-size: 11px;
    margin-top: 4px;
  }

  .thread-select, .provider-select {
    flex: 1;
    background: var(--bg-surface);
    color: var(--text-main);
    border: 1px solid var(--border-strong);
    padding: 4px 6px;
    border-radius: 4px;
    font-size: 11.5px;
    cursor: pointer;
  }

  .model-select {
    flex: 0 0 auto;
    max-width: 130px;
    font-family: var(--font-mono);
    font-size: 11px;
  }

  .messages-container {
    flex: 1;
    overflow-y: auto;
    padding: 14px;
    display: flex;
    flex-direction: column;
    gap: 12px;
  }

  .message-row {
    display: flex;
    width: 100%;
  }

  .message-row.user {
    justify-content: flex-end;
  }

  .message-row.agent, .message-row.system {
    justify-content: flex-start;
  }

  .bubble {
    max-width: 90%;
    padding: 8px 12px;
    border-radius: 8px;
    font-size: 12.5px;
  }

  .message-row.user .bubble {
    background: var(--accent);
    color: #ffffff;
  }

  .message-row.agent .bubble {
    background: var(--bg-panel);
    border: 1px solid var(--border-subtle);
    color: var(--text-main);
  }

  .message-row.system .bubble {
    background: rgba(255, 255, 255, 0.04);
    border: 1px dashed var(--border-strong);
    color: var(--text-muted);
    font-size: 12px;
  }

  .bubble-header {
    display: flex;
    justify-content: space-between;
    gap: 8px;
    margin-bottom: 4px;
    font-size: 11px;
    opacity: 0.8;
  }

  .bubble-content pre {
    white-space: pre-wrap;
    word-break: break-word;
    font-family: inherit;
    margin: 0;
  }

  .run-warning {
    margin-top: 8px;
    color: var(--text-muted);
    font-size: 11px;
  }

  .run-elsewhere {
    padding: 8px 10px;
    border: 1px solid var(--border-subtle);
    border-radius: 6px;
    color: var(--text-muted);
    font-size: 12px;
  }

  .run-elsewhere button {
    margin-left: 6px;
    color: var(--accent);
    cursor: pointer;
  }

  .cursor-pulse {
    display: inline-block;
    color: var(--accent);
    animation: blink 0.8s infinite;
  }

  @keyframes blink {
    0%, 100% { opacity: 1; }
    50% { opacity: 0; }
  }

  /* Approval Card */
  .approval-card {
    background: rgba(99, 102, 241, 0.08);
    border: 1px solid var(--accent);
    border-radius: 8px;
    padding: 12px;
    display: flex;
    flex-direction: column;
    gap: 8px;
    animation: fadeIn 0.2s ease;
  }

  .approval-notice {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 8px 10px;
    border-radius: 6px;
    border: 1px solid var(--warning, #b7791f);
    background: rgba(183, 121, 31, 0.12);
    color: var(--text-main);
    font-size: 12px;
  }

  @keyframes fadeIn {
    from { opacity: 0; transform: translateY(4px); }
    to { opacity: 1; transform: translateY(0); }
  }

  .approval-header {
    display: flex;
    align-items: center;
    gap: 6px;
    font-weight: 600;
    font-size: 12px;
    color: var(--accent);
  }

  .approval-desc {
    font-size: 12px;
    color: var(--text-main);
  }

  .approval-workspace {
    font-size: 10.5px;
    color: var(--text-muted);
    overflow-wrap: anywhere;
  }

  .approval-workspace code {
    font-family: var(--font-mono);
    color: var(--text-main);
  }

  .approval-details {
    font-family: var(--font-mono);
    font-size: 11px;
    color: var(--text-muted);
    background: var(--bg-panel);
    padding: 6px 8px;
    border-radius: 4px;
  }

  .approval-buttons {
    display: flex;
    justify-content: flex-end;
    gap: 8px;
    margin-top: 4px;
  }

  .btn-deny {
    padding: 5px 12px;
    background: var(--bg-hover);
    border: 1px solid var(--border-strong);
    color: var(--text-main);
    border-radius: 4px;
    font-size: 11.5px;
  }

  .btn-allow {
    padding: 5px 14px;
    background: var(--green);
    color: white;
    border-radius: 4px;
    font-weight: 600;
    font-size: 11.5px;
  }

  /* Plan Steps Card */
  .plan-card {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 4px;
    padding: 8px 10px;
    background: var(--bg-panel);
    border: 1px solid var(--border-subtle);
    border-radius: 8px;
  }

  .plan-step {
    display: flex;
    align-items: center;
    gap: 5px;
    font-size: 11px;
    color: var(--text-faint);
  }

  .plan-step.active {
    color: var(--text-main);
    font-weight: 600;
  }

  .plan-step.done {
    color: var(--green);
  }

  .step-dot {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 16px;
    height: 16px;
    border-radius: 50%;
    background: var(--bg-hover);
    font-size: 9px;
  }

  .plan-step.done .step-dot {
    background: var(--green);
    color: white;
  }

  .plan-step.active .step-dot {
    border: 1px solid var(--accent);
  }

  .dot-pulse {
    color: var(--accent);
    font-size: 8px;
    animation: blink 1s infinite;
  }

  .step-connector {
    width: 12px;
    height: 1px;
    background: var(--border-strong);
  }

  .step-connector.done {
    background: var(--green);
  }

  .kind-badge {
    font-size: 9px;
    padding: 1px 6px;
    border-radius: 3px;
    background: var(--amber);
    color: #111;
    font-weight: 700;
    text-transform: uppercase;
  }

  .btn-always {
    padding: 5px 12px;
    background: var(--blue);
    color: white;
    border-radius: 4px;
    font-weight: 600;
    font-size: 11.5px;
  }

  .quick-prompts {
    display: flex;
    flex-direction: column;
    gap: 6px;
    padding: 0 14px 10px;
  }

  .quick-prompts button {
    text-align: left;
    padding: 6px 10px;
    border-radius: 6px;
    background: var(--bg-panel);
    border: 1px solid var(--border-subtle);
    color: var(--text-muted);
    font-size: 12px;
    transition: background 0.15s, color 0.15s;
  }

  .quick-prompts button:hover {
    background: var(--bg-hover);
    color: var(--text-main);
    border-color: var(--accent);
  }

  .input-bar {
    padding: 10px 14px;
    background: var(--bg-panel);
    border-top: 1px solid var(--border-subtle);
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .input-bar textarea {
    width: 100%;
    resize: none;
    padding: 8px;
    font-size: 12.5px;
  }

  .actions {
    display: flex;
    justify-content: flex-end;
  }

  .btn-send {
    padding: 6px 14px;
    background: var(--accent);
    color: white;
    border-radius: 4px;
    font-weight: 500;
    transition: background 0.15s;
  }

  .btn-send:hover:not(:disabled) {
    background: var(--accent-hover);
  }

  .btn-send:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }

  .btn-cancel {
    padding: 6px 14px;
    background: var(--red);
    color: white;
    border-radius: 4px;
    font-weight: 500;
  }
</style>
