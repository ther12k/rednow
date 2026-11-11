<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '../lib/api';
  import type { WorktreeInfo } from '../lib/types';

  let {
    workspacePath = '',
    onSwitchWorkspace,
  }: {
    workspacePath: string;
    onSwitchWorkspace: (path: string) => void;
  } = $props();

  let worktrees = $state<WorktreeInfo[]>([]);
  let secretCandidates = $state<string[]>([]);
  let showCreateModal = $state(false);

  let newBranch = $state('task/agent-' + Math.floor(Math.random() * 1000));
  let newName = $state('task-' + Math.floor(Math.random() * 1000));
  let copySecrets = $state(true);
  let isCreating = $state(false);
  let statusMessage = $state<string | null>(null);

  async function refresh() {
    if (!workspacePath) return;
    try {
      worktrees = await api.listWorktrees(workspacePath);
      secretCandidates = await api.listSecretCandidates(workspacePath);
    } catch (e) {
      console.error('Failed to list worktrees:', e);
    }
  }

  onMount(() => {
    refresh();
  });

  $effect(() => {
    if (workspacePath) {
      refresh();
    }
  });

  async function handleCreate() {
    if (!newBranch.trim() || !newName.trim()) return;
    isCreating = true;
    statusMessage = 'Creating isolated worktree...';
    try {
      const res = await api.createWorktree(workspacePath, newBranch.trim(), newName.trim(), copySecrets);
      statusMessage = `Created worktree for branch ${res.worktree.branch}`;
      showCreateModal = false;
      await refresh();
      // Prompt user or switch
      onSwitchWorkspace(res.worktree.path);
    } catch (e) {
      statusMessage = `Error: ${e}`;
    } finally {
      isCreating = false;
    }
  }

  async function handleDelete(wtPath: string) {
    if (!confirm(`Are you sure you want to remove worktree at ${wtPath}?`)) return;
    try {
      await api.removeWorktree(workspacePath, wtPath, true);
      refresh();
    } catch (e) {
      alert(`Failed to remove worktree: ${e}`);
    }
  }

  async function handleSync(wtPath: string) {
    statusMessage = 'Syncing (ff-only pull)...';
    try {
      const res = await api.syncWorktree(wtPath);
      statusMessage = res || 'Already up to date';
      await refresh();
    } catch (e) {
      statusMessage = `Sync failed: ${e}`;
    }
  }

  async function handleRename(wt: WorktreeInfo) {
    const name = prompt('Rename branch to:', wt.branch);
    if (!name || name === wt.branch) return;
    try {
      await api.renameWorktreeBranch(wt.path, name);
      statusMessage = `Branch renamed to ${name}`;
      await refresh();
    } catch (e) {
      alert(`Rename failed: ${e}`);
    }
  }

  async function handleRevert(wtPath: string) {
    if (!confirm(`Discard ALL uncommitted changes in ${wtPath}? This cannot be undone.`)) return;
    try {
      await api.revertWorktreeChanges(wtPath);
      statusMessage = 'Uncommitted changes discarded';
      await refresh();
    } catch (e) {
      alert(`Revert failed: ${e}`);
    }
  }
</script>

<div class="worktree-panel">
  <div class="panel-header">
    <div class="title-row">
      <span class="icon">🌿</span>
      <span class="title">GIT WORKTREES</span>
    </div>

    <div class="header-actions">
      <button class="btn-new" onclick={() => (showCreateModal = !showCreateModal)}>
        + New Worktree
      </button>
      <button class="btn-refresh" onclick={refresh} title="Refresh">🔄</button>
    </div>
  </div>

  {#if statusMessage}
    <div class="status-banner">
      {statusMessage}
    </div>
  {/if}

  {#if showCreateModal}
    <div class="create-card">
      <div class="create-title">Create Isolated Task Worktree</div>
      <div class="form-group">
        <label for="branch-input">Branch Name:</label>
        <input id="branch-input" type="text" bind:value={newBranch} placeholder="e.g. feat/new-page" />
      </div>

      <div class="form-group">
        <label for="folder-input">Worktree Folder:</label>
        <input id="folder-input" type="text" bind:value={newName} placeholder="e.g. task-auth" />
      </div>

      {#if secretCandidates.length > 0}
        <div class="secrets-group">
          <label class="checkbox-label">
            <input type="checkbox" bind:checked={copySecrets} />
            Copy secret files to isolated worktree:
          </label>
          <div class="secret-tags">
            {#each secretCandidates as sec}
              <span class="secret-tag">🔒 {sec}</span>
            {/each}
          </div>
        </div>
      {/if}

      <div class="modal-actions">
        <button class="btn-cancel" onclick={() => (showCreateModal = false)}>Cancel</button>
        <button class="btn-confirm" onclick={handleCreate} disabled={isCreating}>
          {isCreating ? 'Creating...' : 'Create & Switch'}
        </button>
      </div>
    </div>
  {/if}

  <div class="worktrees-list">
    {#each worktrees as wt}
      <div class="worktree-card" class:active={wt.is_current}>
        <div class="wt-info">
          <div class="wt-branch-row">
            <span class="wt-branch">{wt.branch}</span>
            {#if wt.is_current}
              <span class="active-badge">Active</span>
            {/if}
          </div>
          <span class="wt-path" title={wt.path}>{wt.path}</span>
        </div>

        <div class="wt-actions">
          <button class="btn-icon" onclick={() => handleSync(wt.path)} title="Sync (ff-only pull)">
            ⇅
          </button>
          <button class="btn-icon" onclick={() => handleRename(wt)} title="Rename branch">
            ✏️
          </button>
          <button class="btn-icon" onclick={() => handleRevert(wt.path)} title="Discard uncommitted changes">
            ↩
          </button>
          {#if !wt.is_current}
            <button class="btn-switch" onclick={() => onSwitchWorkspace(wt.path)}>
              Switch
            </button>
            <button class="btn-remove" onclick={() => handleDelete(wt.path)} title="Remove worktree">
              🗑
            </button>
          {/if}
        </div>
      </div>
    {/each}
  </div>
</div>

<style>
  .worktree-panel {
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

  .header-actions {
    display: flex;
    align-items: center;
    gap: 6px;
  }

  .btn-new {
    padding: 3px 8px;
    background: var(--accent);
    color: white;
    border-radius: 4px;
    font-size: 11px;
    font-weight: 500;
  }

  .btn-refresh {
    font-size: 11px;
    opacity: 0.7;
  }

  .status-banner {
    padding: 6px 12px;
    background: var(--accent-faint);
    color: var(--text-main);
    font-size: 11.5px;
    border-bottom: 1px solid var(--border-subtle);
  }

  .create-card {
    padding: 12px;
    background: var(--bg-panel);
    border-bottom: 1px solid var(--border-subtle);
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .create-title {
    font-size: 12px;
    font-weight: 600;
    color: var(--text-main);
  }

  .form-group {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }

  .form-group label {
    font-size: 11px;
    color: var(--text-muted);
  }

  .form-group input {
    padding: 4px 8px;
    font-size: 12px;
  }

  .secrets-group {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 6px;
    background: var(--bg-surface);
    border-radius: 4px;
  }

  .checkbox-label {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: 11px;
    color: var(--text-main);
    cursor: pointer;
  }

  .secret-tags {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
    padding-left: 20px;
  }

  .secret-tag {
    font-family: var(--font-mono);
    font-size: 10px;
    background: var(--bg-hover);
    padding: 2px 6px;
    border-radius: 3px;
    color: var(--text-muted);
  }

  .modal-actions {
    display: flex;
    justify-content: flex-end;
    gap: 6px;
    margin-top: 4px;
  }

  .btn-cancel {
    padding: 4px 10px;
    border-radius: 4px;
    font-size: 11px;
    color: var(--text-muted);
  }

  .btn-confirm {
    padding: 4px 12px;
    background: var(--green);
    color: white;
    border-radius: 4px;
    font-size: 11px;
    font-weight: 600;
  }

  .worktrees-list {
    flex: 1;
    overflow-y: auto;
    padding: 8px;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .worktree-card {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 8px 10px;
    background: var(--bg-panel);
    border: 1px solid var(--border-subtle);
    border-radius: 6px;
  }

  .worktree-card.active {
    border-color: var(--accent);
    background: var(--accent-faint);
  }

  .wt-info {
    display: flex;
    flex-direction: column;
    gap: 2px;
    overflow: hidden;
  }

  .wt-branch-row {
    display: flex;
    align-items: center;
    gap: 6px;
  }

  .wt-branch {
    font-weight: 600;
    font-size: 12.5px;
    color: var(--text-main);
  }

  .active-badge {
    font-size: 9px;
    padding: 1px 4px;
    border-radius: 3px;
    background: var(--green);
    color: white;
    font-weight: 600;
  }

  .wt-path {
    font-family: var(--font-mono);
    font-size: 10.5px;
    color: var(--text-faint);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    max-width: 170px;
  }

  .wt-actions {
    display: flex;
    align-items: center;
    gap: 4px;
  }

  .btn-switch {
    padding: 3px 8px;
    background: var(--bg-hover);
    border: 1px solid var(--border-strong);
    color: var(--text-main);
    border-radius: 4px;
    font-size: 11px;
  }

  .btn-icon {
    font-size: 12px;
    padding: 2px 4px;
    border-radius: 4px;
    opacity: 0.6;
  }
  .btn-icon:hover {
    opacity: 1;
    background: var(--bg-hover);
  }

  .btn-remove {
    font-size: 12px;
    padding: 2px 4px;
    opacity: 0.6;
  }
  .btn-remove:hover {
    opacity: 1;
  }
</style>
