<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from './lib/api';
  import { closeEditorTab } from './lib/editorTabClose.js';
  import { startCaptureTracking } from './lib/captureState.svelte';
  import type { FileEntry, PaletteCommand } from './lib/types';
  import CommandPalette from './components/CommandPalette.svelte';
  import FileTree from './components/FileTree.svelte';
  import Editor from './components/Editor.svelte';
  import Terminal from './components/Terminal.svelte';
  import AgentStudio from './components/AgentStudio.svelte';
  import GitStatusPanel from './components/GitStatusPanel.svelte';
  import WorktreePanel from './components/WorktreePanel.svelte';
  import DevServerPanel from './components/DevServerPanel.svelte';
  import FigmaPanel from './components/FigmaPanel.svelte';
  import CraftPanel from './components/CraftPanel.svelte';
  import PreviewPanel from './components/PreviewPanel.svelte';
  import MemoryPanel from './components/MemoryPanel.svelte';

  // Workspace State
  // Must not default to a machine-specific path: the remembered workspace or
  // the user's Open/Clone action supplies it. Empty skips the startup load.
  let workspacePath = $state('');
  let fileTree = $state<FileEntry[]>([]);
  let activeTab = $state<'files' | 'git' | 'worktrees' | 'servers' | 'figma' | 'craft' | 'memory'>('files');
  let agentPrompt = $state('');

  // Editor State
  interface OpenTab {
    path: string;
    name: string;
    content: string;
    isDirty: boolean;
  }
  let openTabs = $state<OpenTab[]>([]);
  let activeFilePath = $state<string | null>(null);

  // Panel Visibility
  let showSidebar = $state(true);
  let showTerminal = $state(true);
  let showAgentStudio = $state(true);
  let showPreview = $state(false);
  let previewUrl = $state('');
  let paletteOpen = $state(false);
  let showClone = $state(false);
  let cloneUrl = $state('');
  let cloneParent = $state('');
  let cloneBusy = $state(false);
  let cloneError = $state<string | null>(null);

  // New File/Folder state
  let showNewEntryInput = $state<'file' | 'dir' | null>(null);
  let newEntryName = $state('');

  // Toast feedback
  let toastMessage = $state<string | null>(null);

  function showToast(msg: string) {
    toastMessage = msg;
    setTimeout(() => {
      toastMessage = null;
    }, 2500);
  }

  async function loadWorkspace(path: string) {
    if (!path.trim()) return;
    try {
      workspacePath = path;
      fileTree = await api.listFiles(path, 4);
      await api.recordWorkspace(path);
      showToast(`Loaded workspace: ${path.split('/').pop()}`);
    } catch (e) {
      console.error('Failed to load workspace:', e);
      showToast(`Error: ${e}`);
    }
  }

  onMount(async () => {
    // Capture completion is app-scoped: closing the Preview pane mid-capture
    // must not lose the result.
    startCaptureTracking((handler) => api.onPreviewCapture(handler));

    // Check if there is a remembered workspace in db
    try {
      const recents = await api.getRecentWorkspaces();
      if (recents.length > 0) {
        workspacePath = recents[0];
      }
    } catch (e) {}

    loadWorkspace(workspacePath);
  });

  async function openFile(path: string) {
    const existing = openTabs.find((t) => t.path === path);
    if (existing) {
      activeFilePath = path;
      return;
    }

    try {
      const content = await api.readFile(path);
      const name = path.split('/').pop() || path;
      openTabs.push({
        path,
        name,
        content,
        isDirty: false,
      });
      activeFilePath = path;
    } catch (e) {
      showToast(`Cannot read file: ${e}`);
    }
  }

  function closeTab(path: string, e?: MouseEvent) {
    if (e) e.stopPropagation();
    const next = closeEditorTab(openTabs, activeFilePath, path, message => window.confirm(message));
    if (!next) return;

    openTabs = next.tabs;
    activeFilePath = next.activePath;
  }

  async function saveActiveFile() {
    if (!activeFilePath) return;
    const tab = openTabs.find((t) => t.path === activeFilePath);
    if (!tab) return;

    try {
      await api.writeFile(tab.path, tab.content);
      tab.isDirty = false;
      showToast(`Saved ${tab.name}`);
    } catch (e) {
      showToast(`Save failed: ${e}`);
    }
  }

  function handleEditorChange(newContent: string) {
    if (!activeFilePath) return;
    const tab = openTabs.find((t) => t.path === activeFilePath);
    if (tab && tab.content !== newContent) {
      tab.content = newContent;
      tab.isDirty = true;
    }
  }

  async function createNewEntry() {    if (!newEntryName.trim() || !showNewEntryInput) return;
    const fullPath = workspacePath + '/' + newEntryName.trim();
    const isDir = showNewEntryInput === 'dir';

    try {
      await api.createEntry(fullPath, isDir);
      newEntryName = '';
      showNewEntryInput = null;
      await loadWorkspace(workspacePath);
      if (!isDir) {
        openFile(fullPath);
      }
    } catch (e) {
      showToast(`Creation failed: ${e}`);
    }
  }

  const currentTab = $derived(openTabs.find((t) => t.path === activeFilePath));

  function openCloneCard() {
    showClone = !showClone;
    cloneError = null;
    // Default destination: sibling of the current workspace's folder
    const ws = workspacePath.replace(/\/$/, '');
    cloneParent = ws.split('/').slice(0, -1).join('/') || ws;
  }

  async function runClone() {
    const repositoryUrl = cloneUrl.trim();
    const parentDirectory = cloneParent.trim();
    if (!repositoryUrl || cloneBusy) return;
    cloneBusy = true;
    cloneError = null;
    try {
      const target = await api.cloneRepository(repositoryUrl, parentDirectory);
      showClone = false;
      cloneUrl = '';
      await loadWorkspace(target);
    } catch (e) {
      cloneError = String(e);
    } finally {
      cloneBusy = false;
    }
  }

  function goToTab(tab: 'files' | 'git' | 'worktrees' | 'servers' | 'figma' | 'craft' | 'memory') {
    activeTab = tab;
    showSidebar = true;
  }

  const paletteCommands: PaletteCommand[] = [
    { id: 'toggle-explorer', label: 'Toggle Explorer Sidebar', hint: 'View', action: () => (showSidebar = !showSidebar) },
    { id: 'toggle-terminal', label: 'Toggle Terminal', hint: 'View', action: () => (showTerminal = !showTerminal) },
    { id: 'toggle-agent', label: 'Toggle Agent Studio', hint: 'View', action: () => (showAgentStudio = !showAgentStudio) },
    { id: 'toggle-preview', label: 'Toggle App Preview', hint: 'View', keywords: 'browser iframe', action: () => (showPreview = !showPreview) },
    { id: 'tab-files', label: 'Go to Files', hint: 'Sidebar', keywords: 'explorer', action: () => goToTab('files') },
    { id: 'tab-git', label: 'Go to Git Status', hint: 'Sidebar', keywords: 'branches commits changes', action: () => goToTab('git') },
    { id: 'tab-worktrees', label: 'Go to Worktrees', hint: 'Sidebar', keywords: 'isolate task branch', action: () => goToTab('worktrees') },
    { id: 'tab-servers', label: 'Go to Dev Servers', hint: 'Sidebar', keywords: 'preview run', action: () => goToTab('servers') },
    { id: 'tab-figma', label: 'Go to Figma', hint: 'Sidebar', action: () => goToTab('figma') },
    { id: 'tab-craft', label: 'Go to RE Engine', hint: 'Sidebar', keywords: 'craft reverse engineer', action: () => goToTab('craft') },
    { id: 'tab-memory', label: 'Go to Workspace Memory', hint: 'Sidebar', keywords: 'notes remember agent context', action: () => goToTab('memory') },
    { id: 'save-file', label: 'Save Active File', hint: 'Ctrl+S', action: saveActiveFile },
    { id: 'refresh-workspace', label: 'Refresh Workspace', action: () => loadWorkspace(workspacePath) },
    {
      id: 'reveal-workspace',
      label: 'Reveal Workspace in File Manager',
      hint: 'System',
      action: () => api.revealInFileManager(workspacePath).catch(console.error),
    },
  ];

  function handleGlobalKeydown(e: KeyboardEvent) {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') {
      e.preventDefault();
      paletteOpen = !paletteOpen;
    }
  }
</script>

<svelte:window onkeydown={handleGlobalKeydown} />

<div class="app-layout">
  <!-- Top Navigation Header -->
  <header class="app-header">
    <div class="brand">
      <span class="logo">⚡</span>
      <span class="brand-text">REDNOW</span>
      <span class="badge">STUDIO</span>
    </div>

    <!-- Workspace Directory Input -->
    <div class="workspace-bar">
      <span class="folder-icon">📂</span>
      <input
        type="text"
        bind:value={workspacePath}
        onkeydown={(e) => e.key === 'Enter' && loadWorkspace(workspacePath)}
        placeholder="Workspace path..."
      />
      <button class="btn-load" onclick={() => loadWorkspace(workspacePath)} disabled={cloneBusy}>Open</button>
      <button
        class="btn-load"
        onclick={openCloneCard}
        disabled={cloneBusy}
        title={cloneBusy ? 'Clone in progress' : 'Clone a git repository'}
      >Clone</button>
    </div>

    {#if showClone}
      <div class="clone-card">
        <label class="clone-label" for="clone-url">Repository URL</label>
        <input
          id="clone-url"
          type="text"
          bind:value={cloneUrl}
          placeholder="https://github.com/owner/repo.git"
          onkeydown={(e) => e.key === 'Enter' && runClone()}
          disabled={cloneBusy}
        />
        <label class="clone-label" for="clone-parent">Clone into</label>
        <input id="clone-parent" type="text" bind:value={cloneParent} disabled={cloneBusy} />
        {#if cloneError}
          <div class="clone-error" role="alert">{cloneError}</div>
        {/if}
        <div class="clone-actions">
          <button class="btn-load" onclick={() => (showClone = false)} disabled={cloneBusy}>Cancel</button>
          <button class="btn-load btn-clone-go" onclick={runClone} disabled={cloneBusy || !cloneUrl.trim()}>
            {cloneBusy ? 'Cloning…' : 'Clone & Open'}
          </button>
        </div>
      </div>
    {/if}

    <!-- View / Tool Toggles -->
    <div class="header-tools">
      <button
        class="tool-btn"
        class:active={showSidebar}
        onclick={() => (showSidebar = !showSidebar)}
        title="Toggle Left Explorer"
      >
        📁 Explorer
      </button>

      <button
        class="tool-btn"
        class:active={showTerminal}
        onclick={() => (showTerminal = !showTerminal)}
        title="Toggle Bottom Terminal"
      >
        🖥 Terminal
      </button>

      <button
        class="tool-btn"
        class:active={showPreview}
        onclick={() => (showPreview = !showPreview)}
        title="Toggle App Preview"
      >
        🌐 Preview
      </button>

      <button
        class="tool-btn"
        class:active={showAgentStudio}
        onclick={() => (showAgentStudio = !showAgentStudio)}
        title="Toggle Agent Studio"
      >
        ✨ Agent Studio
      </button>

      {#if currentTab?.isDirty}
        <button class="btn-save" onclick={saveActiveFile}>
          💾 Save (Ctrl+S)
        </button>
      {/if}
    </div>
  </header>

  <!-- Body Container -->
  <div class="app-body">
    <!-- Left Sidebar: Explorer, Git, Worktrees, DevServers -->
    {#if showSidebar}
      <aside class="sidebar">
        <div class="sidebar-tabs">
          <button
            class="tab-btn"
            class:active={activeTab === 'files'}
            onclick={() => (activeTab = 'files')}
            title="Files"
          >
            Files
          </button>
          <button
            class="tab-btn"
            class:active={activeTab === 'git'}
            onclick={() => (activeTab = 'git')}
            title="Git Status & Diffs"
          >
            Git
          </button>
          <button
            class="tab-btn"
            class:active={activeTab === 'worktrees'}
            onclick={() => (activeTab = 'worktrees')}
            title="Git Worktrees"
          >
            Worktrees
          </button>
          <button
            class="tab-btn"
            class:active={activeTab === 'servers'}
            onclick={() => (activeTab = 'servers')}
            title="Dev Servers & Live Preview"
          >
            Servers
          </button>
          <button
            class="tab-btn"
            class:active={activeTab === 'figma'}
            onclick={() => (activeTab = 'figma')}
            title="Figma Studio & Token Extraction"
          >
            Figma
          </button>
          <button
            class="tab-btn"
            class:active={activeTab === 'craft'}
            onclick={() => (activeTab = 'craft')}
            title="Craft Anything RE Engine"
          >
            RE
          </button>
          <button
            class="tab-btn"
            class:active={activeTab === 'memory'}
            onclick={() => (activeTab = 'memory')}
            title="Workspace memory injected into agent runs"
          >
            Memory
          </button>
        </div>

        <div class="sidebar-content">
          {#if activeTab === 'files'}
            <div class="files-container">
              <div class="files-toolbar">
                <span class="toolbar-title">EXPLORER</span>
                <div class="toolbar-actions">
                  <button onclick={() => (showNewEntryInput = showNewEntryInput === 'file' ? null : 'file')} title="New File">+ File</button>
                  <button onclick={() => (showNewEntryInput = showNewEntryInput === 'dir' ? null : 'dir')} title="New Folder">+ Folder</button>
                  <button onclick={() => loadWorkspace(workspacePath)} title="Refresh">🔄</button>
                </div>
              </div>

              {#if showNewEntryInput}
                <div class="new-entry-row">
                  <span class="new-icon">{showNewEntryInput === 'file' ? '📄' : '📁'}</span>
                  <input
                    type="text"
                    bind:value={newEntryName}
                    placeholder="Name (e.g. index.ts)"
                    onkeydown={(e) => {
                      if (e.key === 'Enter') createNewEntry();
                      if (e.key === 'Escape') showNewEntryInput = null;
                    }}
                  />
                  <button onclick={createNewEntry}>OK</button>
                  <button onclick={() => showNewEntryInput = null}>✕</button>
                </div>
              {/if}

              <div class="tree-container">
                <FileTree
                  entries={fileTree}
                  selectedPath={activeFilePath || ''}
                  onSelectFile={openFile}
                />
              </div>
            </div>
          {:else if activeTab === 'git'}
            <GitStatusPanel
              {workspacePath}
              onSelectFile={openFile}
            />
          {:else if activeTab === 'worktrees'}
            <WorktreePanel
              {workspacePath}
              onSwitchWorkspace={loadWorkspace}
            />
          {:else if activeTab === 'servers'}
            <DevServerPanel
              {workspacePath}
              onPreviewUrl={(url) => {
                previewUrl = url;
                showPreview = true;
              }}
            />
          {:else if activeTab === 'figma'}
            <FigmaPanel
              onSendPrompt={(p) => {
                agentPrompt = p;
                showAgentStudio = true;
              }}
            />
          {:else if activeTab === 'craft'}
            <CraftPanel
              {workspacePath}
              onSendPrompt={(p) => {
                agentPrompt = p;
                showAgentStudio = true;
              }}
            />
          {:else if activeTab === 'memory'}
            {#key workspacePath}
              <MemoryPanel {workspacePath} />
            {/key}
          {/if}
        </div>
      </aside>
    {/if}

    <!-- Center Section: Editor & Terminal -->
    <main class="center-stage">
      <!-- Editor Tab Bar -->
      <div class="editor-tabs-bar">
        {#each openTabs as tab (tab.path)}
          <!-- svelte-ignore a11y_click_events_have_key_events -->
          <!-- svelte-ignore a11y_no_static_element_interactions -->
          <div
            class="editor-tab"
            class:active={tab.path === activeFilePath}
            onclick={() => (activeFilePath = tab.path)}
          >
            <span class="tab-name">{tab.name}</span>
            {#if tab.isDirty}
              <span class="dirty-dot">●</span>
            {/if}
            <button class="close-btn" onclick={(e) => closeTab(tab.path, e)}>✕</button>
          </div>
        {/each}
      </div>

      <!-- Editor Canvas Area + Preview split -->
      <div class="editor-area">
        <div class="editor-pane">
          {#if currentTab}
            {#key currentTab.path}
              <Editor
                content={currentTab.content}
                filePath={currentTab.path}
                onSave={saveActiveFile}
                onChange={handleEditorChange}
              />
            {/key}
          {:else}
            <div class="empty-editor">
              <div class="empty-box">
                <div class="empty-icon">⚡</div>
                <h2>Rednow Studio</h2>
                <p>Select a file from the explorer, prompt an agent, or spin up a dev server.</p>
                <div class="shortcuts">
                  <span><kbd>Ctrl+S</kbd> Save File</span>
                  <span><kbd>Enter</kbd> Send Agent Prompt</span>
                </div>
              </div>
            </div>
          {/if}
        </div>

        {#if showPreview}
          <div class="preview-pane">
            <PreviewPanel {workspacePath} initialUrl={previewUrl} />
          </div>
        {/if}
      </div>

      <!-- Bottom Terminal Panel -->
      {#if showTerminal}
        <div class="terminal-panel">
          <div class="terminal-bar">
            <span class="terminal-title">🖥 TERMINAL (PTY)</span>
            <button class="terminal-close" onclick={() => (showTerminal = false)}>✕</button>
          </div>
          <div class="terminal-body">
            <Terminal cwd={workspacePath} />
          </div>
        </div>
      {/if}
    </main>

    <!-- Right Sidebar: Agent Studio -->
    {#if showAgentStudio}
      <aside class="agent-panel">
        <AgentStudio {workspacePath} externalPrompt={agentPrompt} />
      </aside>
    {/if}
  </div>

  <!-- Toast Notification -->
  {#if toastMessage}
    <div class="toast">
      {toastMessage}
    </div>
  {/if}

  <!-- Command Palette (Ctrl+K) -->
  <CommandPalette open={paletteOpen} commands={paletteCommands} onclose={() => (paletteOpen = false)} />
</div>

<style>
  .app-layout {
    display: flex;
    flex-direction: column;
    width: 100vw;
    height: 100vh;
    background: var(--bg-app);
  }

  .app-header {
    height: 42px;
    background: var(--bg-surface);
    border-bottom: 1px solid var(--border-subtle);
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 0 14px;
    gap: 16px;
    position: relative;
  }

  .clone-card {
    position: absolute;
    top: 44px;
    left: 14px;
    width: 420px;
    max-width: calc(100vw - 28px);
    background: var(--bg-panel);
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-md);
    box-shadow: var(--shadow-raised), 0 12px 32px rgba(0, 0, 0, 0.45);
    padding: 10px 12px;
    display: flex;
    flex-direction: column;
    gap: 4px;
    z-index: 100;
  }

  .clone-label {
    font-size: 10.5px;
    color: var(--text-muted);
    margin-top: 2px;
  }

  .clone-card input {
    padding: 4px 8px;
    font-size: 12px;
  }

  .clone-error {
    margin-top: 4px;
    padding: 6px 8px;
    background: var(--accent-faint);
    border-radius: 4px;
    color: var(--red);
    font-size: 11px;
    line-height: 1.4;
    word-break: break-word;
  }

  .clone-actions {
    display: flex;
    justify-content: flex-end;
    gap: 6px;
    margin-top: 6px;
  }

  .btn-clone-go {
    background: var(--accent);
    color: white;
    border-color: transparent;
  }

  .btn-clone-go:disabled {
    opacity: 0.5;
    cursor: default;
  }

  .brand {
    display: flex;
    align-items: center;
    gap: 6px;
    font-weight: 700;
    font-size: 14px;
    letter-spacing: 0.5px;
  }

  .logo {
    color: var(--accent);
  }

  .badge {
    font-size: 9px;
    padding: 2px 5px;
    border-radius: 4px;
    background: var(--accent-faint);
    color: var(--accent);
    font-weight: 600;
  }

  .workspace-bar {
    display: flex;
    align-items: center;
    gap: 6px;
    flex: 1;
    max-width: 500px;
  }

  .workspace-bar input {
    flex: 1;
    padding: 4px 8px;
    font-size: 12px;
  }

  .btn-load {
    padding: 4px 10px;
    background: var(--bg-hover);
    border: 1px solid var(--border-strong);
    border-radius: 4px;
    font-size: 12px;
  }

  .btn-load:disabled {
    opacity: 0.5;
    cursor: default;
  }

  :global(button:focus-visible),
  :global(a:focus-visible),
  :global(input:focus-visible),
  :global(textarea:focus-visible),
  :global(select:focus-visible) {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }

  .header-tools {
    display: flex;
    align-items: center;
    gap: 8px;
  }

  .tool-btn {
    padding: 4px 8px;
    border-radius: 4px;
    font-size: 12px;
    color: var(--text-muted);
    transition: background 0.15s, color 0.15s;
  }

  .tool-btn.active {
    background: var(--bg-hover);
    color: var(--text-main);
  }

  .btn-save {
    padding: 4px 10px;
    background: var(--green);
    color: white;
    border-radius: 4px;
    font-size: 12px;
    font-weight: 600;
  }

  .app-body {
    flex: 1;
    display: flex;
    overflow: hidden;
  }

  /* Left Sidebar */
  .sidebar {
    width: 270px;
    background: var(--bg-surface);
    border-right: 1px solid var(--border-subtle);
    display: flex;
    flex-direction: column;
  }

  .sidebar-tabs {
    display: flex;
    background: var(--bg-panel);
    border-bottom: 1px solid var(--border-subtle);
  }

  .tab-btn {
    flex: 1;
    padding: 8px 4px;
    font-size: 11px;
    font-weight: 500;
    color: var(--text-muted);
    text-align: center;
  }

  .tab-btn.active {
    color: var(--text-main);
    border-bottom: 2px solid var(--accent);
    font-weight: 600;
  }

  .sidebar-content {
    flex: 1;
    overflow-y: auto;
  }

  .files-container {
    display: flex;
    flex-direction: column;
    height: 100%;
  }

  .files-toolbar {
    display: flex;
    justify-content: space-between;
    align-items: center;
    padding: 6px 10px;
    border-bottom: 1px solid var(--border-subtle);
  }

  .toolbar-title {
    font-size: 10.5px;
    font-weight: 600;
    color: var(--text-faint);
  }

  .toolbar-actions {
    display: flex;
    gap: 4px;
  }

  .toolbar-actions button {
    font-size: 10px;
    padding: 2px 6px;
    border-radius: 3px;
    background: var(--bg-hover);
    border: 1px solid var(--border-subtle);
    color: var(--text-muted);
  }

  .toolbar-actions button:hover {
    color: var(--text-main);
  }

  .new-entry-row {
    display: flex;
    align-items: center;
    gap: 4px;
    padding: 4px 8px;
    background: var(--bg-panel);
    border-bottom: 1px solid var(--border-subtle);
  }

  .new-entry-row input {
    flex: 1;
    font-size: 11px;
    padding: 2px 4px;
  }

  .new-entry-row button {
    font-size: 10px;
    padding: 2px 5px;
    border-radius: 3px;
    background: var(--bg-hover);
  }

  .tree-container {
    padding: 8px;
    flex: 1;
    overflow-y: auto;
  }

  /* Center Stage */
  .center-stage {
    flex: 1;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  .editor-tabs-bar {
    height: 34px;
    background: var(--bg-surface);
    border-bottom: 1px solid var(--border-subtle);
    display: flex;
    align-items: center;
    overflow-x: auto;
  }

  .editor-tab {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 0 12px;
    height: 100%;
    border-right: 1px solid var(--border-subtle);
    font-size: 12px;
    color: var(--text-muted);
    cursor: pointer;
    background: var(--bg-surface);
  }

  .editor-tab.active {
    background: var(--bg-panel);
    color: var(--text-main);
    border-top: 2px solid var(--accent);
  }

  .dirty-dot {
    color: var(--amber);
    font-size: 10px;
  }

  .close-btn {
    font-size: 10px;
    opacity: 0.6;
    margin-left: 4px;
  }

  .close-btn:hover {
    opacity: 1;
  }

  .editor-area {
    flex: 1;
    position: relative;
    overflow: hidden;
    display: flex;
  }

  .editor-pane {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
  }

  .preview-pane {
    width: 45%;
    min-width: 320px;
    border-left: 1px solid var(--border-subtle);
    overflow: hidden;
  }

  .empty-editor {
    width: 100%;
    height: 100%;
    display: flex;
    align-items: center;
    justify-content: center;
    background: var(--bg-app);
  }

  .empty-box {
    text-align: center;
    max-width: 380px;
  }

  .empty-icon {
    font-size: 36px;
    margin-bottom: 12px;
  }

  .empty-box h2 {
    font-size: 18px;
    margin-bottom: 8px;
  }

  .empty-box p {
    color: var(--text-muted);
    font-size: 13px;
    margin-bottom: 16px;
  }

  .shortcuts {
    display: flex;
    justify-content: center;
    gap: 16px;
    font-size: 12px;
    color: var(--text-faint);
  }

  .shortcuts kbd {
    background: var(--bg-panel);
    border: 1px solid var(--border-strong);
    padding: 2px 6px;
    border-radius: 4px;
    color: var(--text-main);
  }

  /* Bottom Terminal Panel */
  .terminal-panel {
    height: 220px;
    border-top: 1px solid var(--border-subtle);
    display: flex;
    flex-direction: column;
    background: var(--bg-app);
  }

  .terminal-bar {
    display: flex;
    justify-content: space-between;
    align-items: center;
    padding: 4px 10px;
    background: var(--bg-surface);
    border-bottom: 1px solid var(--border-subtle);
    font-size: 11px;
    color: var(--text-muted);
  }

  .terminal-body {
    flex: 1;
    overflow: hidden;
  }

  .terminal-close {
    font-size: 10px;
  }

  /* Right Agent Panel */
  .agent-panel {
    width: 370px;
    height: 100%;
  }

  .toast {
    position: fixed;
    bottom: 20px;
    right: 20px;
    background: var(--accent);
    color: white;
    padding: 8px 16px;
    border-radius: 6px;
    font-size: 12px;
    box-shadow: 0 4px 12px rgba(0, 0, 0, 0.4);
    z-index: 999;
  }
</style>
