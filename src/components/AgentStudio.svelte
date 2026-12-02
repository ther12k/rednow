<script lang="ts">
  import { onMount, onDestroy } from 'svelte';
  import { api } from '../lib/api';
  import type { AgentMessage, AgentProviderInfo, AgentModelInfo, AgentApprovalRequest, DbConversation } from '../lib/types';

  let {
    workspacePath = '',
    externalPrompt = '',
  }: {
    workspacePath: string;
    externalPrompt?: string;
  } = $props();

  $effect(() => {
    if (externalPrompt) {
      inputPrompt = externalPrompt;
      scrollToBottom();
    }
  });

  let providers = $state<AgentProviderInfo[]>([]);
  let selectedProvider = $state<string>('Rednow Assistant');
  let models = $state<AgentModelInfo[]>([]);
  let selectedModel = $state<string>('');

  const providerModels = $derived(models.filter((m) => m.provider === selectedProvider));

  let conversations = $state<DbConversation[]>([]);
  let activeConversationId = $state<string | null>(null);

  let messages = $state<AgentMessage[]>([]);
  let inputPrompt = $state('');
  let isRunning = $state(false);
  let currentRunId = $state<string | null>(null);

  let pendingApproval = $state<AgentApprovalRequest | null>(null);
  let approvalNotice = $state<string | null>(null);
  let planSteps = $state<{ id: string; label: string; state: string }[]>([]);

  let unlistenStream: (() => void) | null = null;
  let unlistenApproval: (() => void) | null = null;
  let unlistenPlan: (() => void) | null = null;
  let chatScrollElement: HTMLDivElement;

  async function loadConversations() {
    if (!workspacePath) return;
    try {
      conversations = await api.listConversations(workspacePath);
      if (conversations.length > 0) {
        if (!activeConversationId || !conversations.some((c) => c.id === activeConversationId)) {
          selectConversation(conversations[0].id);
        }
      } else {
        await startNewConversation();
      }
    } catch (e) {
      console.error('Failed to load conversations:', e);
    }
  }

  async function selectConversation(convId: string) {
    activeConversationId = convId;
    try {
      const dbMsgs = await api.getMessages(convId);
      if (dbMsgs.length > 0) {
        messages = dbMsgs.map((m) => ({
          id: m.id,
          sender: m.sender as 'user' | 'agent' | 'system',
          content: m.content,
          timestamp: new Date(m.created_at),
        }));
      } else {
        messages = [
          {
            id: 'welcome',
            sender: 'system',
            content: 'Rednow Agent Studio initialized. You can bring your own agent CLI (Claude Code, OpenAI Codex) or use the local assistant.',
            timestamp: new Date(),
          },
        ];
      }
      scrollToBottom();
    } catch (e) {
      console.error('Failed to load messages:', e);
    }
  }

  async function startNewConversation() {
    const id = 'conv-' + Date.now();
    const title = 'Chat ' + (conversations.length + 1);
    try {
      const newConv = await api.createConversation(id, workspacePath, title, selectedProvider);
      conversations.unshift(newConv);
      activeConversationId = id;
      messages = [
        {
          id: 'welcome',
          sender: 'system',
          content: 'Rednow Agent Studio initialized. You can bring your own agent CLI (Claude Code, OpenAI Codex) or use the local assistant.',
          timestamp: new Date(),
        },
      ];
      scrollToBottom();
    } catch (e) {
      console.error('Failed to create conversation:', e);
    }
  }

  onMount(async () => {
    try {
      const detected = await api.detectProviders();
      providers = [
        {
          name: 'Rednow Assistant',
          installed: true,
          path: 'builtin',
          version: '0.1.0',
        },
        ...detected,
      ];

      const installed = providers.find((p) => p.installed && p.name !== 'Rednow Assistant');
      if (installed) {
        selectedProvider = installed.name;
      }
    } catch (e) {
      console.error('Failed to detect providers:', e);
    }

    // Model catalog (Wonder parity: readClaudeModels/setAgentModel)
    try {
      models = await api.listAgentModels();
      const saved = await api.getSetting('agent.model');
      if (saved) selectedModel = saved;
    } catch {
      /* model picker stays hidden */
    }

    await loadConversations();

    // Subscribe to agent streaming events
    unlistenStream = await api.onAgentStream((payload) => {
      if (payload.run_id === currentRunId) {
        const lastMsg = messages[messages.length - 1];
        if (lastMsg && lastMsg.sender === 'agent' && lastMsg.isStreaming) {
          lastMsg.content += payload.chunk;
          if (payload.is_done) {
            lastMsg.isStreaming = false;
            isRunning = false;
            // Save to SQLite
            if (activeConversationId) {
              api.saveMessage(lastMsg.id, activeConversationId, 'agent', lastMsg.content).catch(() => {});
            }
            // System notification, like Wonder's agent-done attention flow
            api.showSystemNotification('Rednow', 'Agent run finished').catch(() => {});
          }
        }
        scrollToBottom();
      }
    });

    // Subscribe to interactive approval requests
    unlistenApproval = await api.onApprovalRequest((request) => {
      if (request.run_id === currentRunId && request.workspace) {
        pendingApproval = request;
        scrollToBottom();
      }
    });

    // Subscribe to plan progress (Study -> Build -> Check -> Ready)
    unlistenPlan = await api.onAgentPlan((payload) => {
      if (payload.run_id === currentRunId) {
        planSteps = payload.steps;
      }
    });
  });

  onDestroy(() => {
    if (unlistenStream) unlistenStream();
    if (unlistenApproval) unlistenApproval();
    if (unlistenPlan) unlistenPlan();
  });

  $effect(() => {
    if (workspacePath) {
      loadConversations();
    }
  });

  // Keep the model selection valid for the active provider (default wins)
  $effect(() => {
    if (providerModels.length > 0 && !providerModels.some((m) => m.id === selectedModel)) {
      selectedModel = (providerModels.find((m) => m.is_default) || providerModels[0]).id;
    }
  });

  function scrollToBottom() {
    setTimeout(() => {
      if (chatScrollElement) {
        chatScrollElement.scrollTop = chatScrollElement.scrollHeight;
      }
    }, 20);
  }

  async function submitPrompt() {
    const text = inputPrompt.trim();
    if (!text || isRunning) return;

    if (!activeConversationId) {
      await startNewConversation();
    }

    inputPrompt = '';
    const runId = 'run-' + Date.now();
    currentRunId = runId;
    isRunning = true;
    pendingApproval = null;
    planSteps = [];

    const userMsgId = 'user-' + Date.now();
    const userMsg: AgentMessage = {
      id: userMsgId,
      sender: 'user',
      content: text,
      timestamp: new Date(),
    };
    messages.push(userMsg);

    if (activeConversationId) {
      api.saveMessage(userMsgId, activeConversationId, 'user', text).catch(() => {});
    }

    const agentMsgId = 'agent-' + Date.now();
    messages.push({
      id: agentMsgId,
      sender: 'agent',
      content: '',
      timestamp: new Date(),
      isStreaming: true,
    });

    scrollToBottom();

    try {
      await api.runAgentPrompt(
        runId,
        activeConversationId || '',
        workspacePath,
        text,
        selectedProvider,
        selectedModel || undefined
      );
    } catch (e) {
      const lastMsg = messages[messages.length - 1];
      if (lastMsg) {
        lastMsg.content += `\n[Error: ${e}]`;
        lastMsg.isStreaming = false;
      }
      isRunning = false;
    }
  }

  async function cancelRun() {
    if (!isRunning) return;
    try {
      await api.cancelAgent();
      isRunning = false;
      pendingApproval = null;
      const lastMsg = messages[messages.length - 1];
      if (lastMsg && lastMsg.isStreaming) {
        lastMsg.isStreaming = false;
        lastMsg.content += '\n[Cancelled]';
        if (activeConversationId) {
          api.saveMessage(lastMsg.id, activeConversationId, 'agent', lastMsg.content).catch(() => {});
        }
      }
    } catch (e) {
      console.error('Failed to cancel agent:', e);
    }
  }

  async function respondToApproval(allowed: boolean, remember: boolean) {
    const request = pendingApproval;
    if (!request) return;
    // Settle the visible request before invoking the backend. The backend uses
    // its stored request metadata (including workspace and kind) for policy writes.
    pendingApproval = null;
    try {
      await api.respondApproval(request.request_id, allowed, remember);
    } catch (e) {
      // The one-time decision may already be applied while remembering it
      // failed. Say so; do not reopen a settled request.
      approvalNotice =
        remember && allowed
          ? `This action was allowed once, but the "always" policy could not be saved: ${e}. You will be asked again next time.`
          : `The approval response could not be delivered: ${e}. The agent may still be waiting.`;
    }
  }

  function handleKeyDown(e: KeyboardEvent) {
    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault();
      submitPrompt();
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
        <button class="btn-new-chat" onclick={startNewConversation} title="Start new conversation thread">
          + New Chat
        </button>
      </div>
    </div>

    <!-- Provider and Thread selection -->
    <div class="header-selectors">
      {#if conversations.length > 1}
        <select class="thread-select" bind:value={activeConversationId} onchange={() => activeConversationId && selectConversation(activeConversationId)}>
          {#each conversations as c}
            <option value={c.id}>{c.title}</option>
          {/each}
        </select>
      {/if}

      <select class="provider-select" bind:value={selectedProvider} disabled={isRunning}>
        {#each providers as p}
          <option value={p.name} disabled={!p.installed}>
            {p.name} {p.installed ? (p.version ? `(${p.version})` : '✓') : '(not installed)'}
          </option>
        {/each}
      </select>

      {#if providerModels.length > 0}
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
  </div>

  <!-- Messages Scroll Area -->
  <div class="messages-container" bind:this={chatScrollElement}>
    {#each messages as msg (msg.id)}
      <div class="message-row {msg.sender}">
        <div class="bubble">
          <div class="bubble-header">
            <span class="sender-name">
              {#if msg.sender === 'user'}
                You
              {:else if msg.sender === 'agent'}
                {selectedProvider}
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
          </div>
        </div>
      </div>
    {/each}

    <!-- Plan Steps (Study -> Build -> Check -> Ready) -->
    {#if planSteps.length > 0 && isRunning}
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
          <span class="approval-title">Approval Required: {pendingApproval.tool_name}</span>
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
            ✓✓ Always ({pendingApproval.kind})
          </button>
        </div>
      </div>
    {/if}
  </div>

  <!-- Quick Prompts -->
  {#if messages.length <= 2 && !isRunning}
    <div class="quick-prompts">
      <button onclick={() => { inputPrompt = 'Analyze codebase architecture and describe modules.'; submitPrompt(); }}>
        🔍 Analyze codebase
      </button>
      <button onclick={() => { inputPrompt = 'Check git status and pending changes in this workspace.'; submitPrompt(); }}>
        🌿 Check git status
      </button>
      <button onclick={() => { inputPrompt = 'Create a git worktree for an isolated task.'; submitPrompt(); }}>
        🌱 Create worktree
      </button>
    </div>
  {/if}

  <!-- Prompt Input Footer -->
  <div class="input-bar">
    <textarea
      placeholder="Ask {selectedProvider} to inspect code, run tasks or edit files..."
      bind:value={inputPrompt}
      onkeydown={handleKeyDown}
      rows="2"
      disabled={isRunning}
    ></textarea>

    <div class="actions">
      {#if isRunning}
        <button class="btn-cancel" onclick={cancelRun}>
          ⏹ Stop
        </button>
      {:else}
        <button class="btn-send" onclick={submitPrompt} disabled={!inputPrompt.trim()}>
          ➤ Send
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
