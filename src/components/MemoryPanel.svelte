<script lang="ts">
  import { onDestroy } from 'svelte';
  import { api } from '../lib/api';
  import type { MemoryNote } from '../lib/types';

  let {
    workspacePath = '',
  }: {
    workspacePath: string;
  } = $props();

  let notes = $state<MemoryNote[]>([]);
  let editing = $state<MemoryNote | null>(null);
  let draftWorkspace = $state<string | null>(null);
  let isNew = $state(false);
  let editTitle = $state('');
  let editTags = $state('');
  let editContent = $state('');
  let statusMessage = $state<string | null>(null);
  let loadError = $state<string | null>(null);
  let isLoading = $state(false);
  let requestId = 0;
  let observedWorkspace = $state<string | null>(null);
  let statusTimer: ReturnType<typeof setTimeout> | null = null;

  function clearEditor() {
    editing = null;
    draftWorkspace = null;
    isNew = false;
    editTitle = '';
    editTags = '';
    editContent = '';
  }

  function showStatus(message: string) {
    statusMessage = message;
    if (statusTimer) clearTimeout(statusTimer);
    statusTimer = setTimeout(() => {
      statusMessage = null;
      statusTimer = null;
    }, 2500);
  }

  async function refresh(requestedWorkspace = workspacePath) {
    const thisRequest = ++requestId;
    if (!requestedWorkspace) {
      notes = [];
      isLoading = false;
      loadError = null;
      return;
    }

    isLoading = true;
    loadError = null;
    try {
      const result = await api.listMemoryNotes(requestedWorkspace);
      if (thisRequest !== requestId || requestedWorkspace !== workspacePath) return;
      notes = result.filter((note) => note.workspace === requestedWorkspace);
    } catch (e) {
      if (thisRequest !== requestId || requestedWorkspace !== workspacePath) return;
      console.error('Failed to list memory notes:', e);
      loadError = `Could not load workspace memory: ${e}`;
      notes = [];
    } finally {
      if (thisRequest === requestId && requestedWorkspace === workspacePath) {
        isLoading = false;
      }
    }
  }

  $effect.pre(() => {
    const nextWorkspace = workspacePath;
    if (nextWorkspace === observedWorkspace) return;
    observedWorkspace = nextWorkspace;
    requestId++;
    notes = [];
    clearEditor();
    statusMessage = null;
    loadError = null;
    isLoading = Boolean(nextWorkspace);
    if (statusTimer) {
      clearTimeout(statusTimer);
      statusTimer = null;
    }
    if (nextWorkspace) void refresh(nextWorkspace);
  });

  onDestroy(() => {
    requestId++;
    if (statusTimer) clearTimeout(statusTimer);
  });

  function startNew() {
    if (!workspacePath) return;
    isNew = true;
    editing = null;
    draftWorkspace = workspacePath;
    editTitle = '';
    editTags = '';
    editContent = '';
  }

  function startEdit(note: MemoryNote) {
    if (note.workspace !== workspacePath) return;
    isNew = false;
    editing = note;
    draftWorkspace = note.workspace;
    editTitle = note.title;
    editTags = note.tags;
    editContent = note.content;
  }

  async function save() {
    const targetWorkspace = draftWorkspace;
    const title = editTitle.trim();
    const content = editContent;
    const tags = editTags.trim();
    const savedNoteId = isNew ? null : editing?.id ?? null;
    if (!title || !targetWorkspace || targetWorkspace !== workspacePath) return;

    try {
      if (isNew) {
        await api.createMemoryNote(
          'note-' + Date.now(),
          targetWorkspace,
          title,
          content,
          tags
        );
      } else if (editing?.workspace === targetWorkspace) {
        await api.updateMemoryNote(
          editing.id,
          targetWorkspace,
          title,
          content,
          tags
        );
      } else {
        return;
      }

      if (targetWorkspace !== workspacePath) return;
      showStatus(
        isNew
          ? `Saved '${title}' — attached to future agent runs`
          : `Saved '${title}'`
      );
      // Only clear the editor if it still shows the draft that was submitted;
      // a newer draft (or another note) must survive an in-flight save.
      const currentNoteId = isNew ? null : editing?.id ?? null;
      if (
        draftWorkspace === targetWorkspace &&
        editTitle.trim() === title &&
        editContent === content &&
        currentNoteId === savedNoteId
      ) {
        clearEditor();
      }
      await refresh(targetWorkspace);
    } catch (e) {
      if (targetWorkspace === workspacePath) showStatus(`Save failed: ${e}`);
    }
  }

  async function remove(note: MemoryNote) {
    const targetWorkspace = note.workspace;
    if (targetWorkspace !== workspacePath) return;
    if (!confirm(`Delete note '${note.title}'? This cannot be undone.`)) return;
    if (targetWorkspace !== workspacePath) return;
    try {
      await api.deleteMemoryNote(note.id, targetWorkspace);
      if (targetWorkspace !== workspacePath) return;
      if (editing?.id === note.id && editing.workspace === targetWorkspace) clearEditor();
      await refresh(targetWorkspace);
    } catch (e) {
      if (targetWorkspace === workspacePath) alert(`Delete failed: ${e}`);
    }
  }

  function formatDate(ms: number): string {
    return new Intl.DateTimeFormat(undefined, {
      month: 'short',
      day: 'numeric',
      hour: '2-digit',
      minute: '2-digit',
    }).format(new Date(ms));
  }
</script>

<div class="memory-panel">
  <div class="panel-header">
    <div class="title-row">
      <span class="icon">🧠</span>
      <span class="title">WORKSPACE MEMORY</span>
    </div>
    <div class="header-actions">
      <button class="btn-new" onclick={startNew} disabled={!workspacePath}>+ Note</button>
      <button class="btn-refresh" onclick={() => refresh()} disabled={isLoading} title="Refresh">🔄</button>
    </div>
  </div>

  {#if statusMessage}
    <div class="status-banner" role="status" aria-live="polite">{statusMessage}</div>
  {/if}
  {#if loadError}
    <div class="load-error" role="alert">{loadError}</div>
  {/if}

  {#if isNew || editing}
    <div class="editor-card">
      <label class="field-label" for="memory-title">Title</label>
      <input
        id="memory-title"
        type="text"
        bind:value={editTitle}
        placeholder="e.g. Design tokens source"
      />

      <label class="field-label" for="memory-tags">Tags (comma-separated)</label>
      <input
        id="memory-tags"
        type="text"
        bind:value={editTags}
        placeholder="e.g. design, conventions"
      />

      <label class="field-label" for="memory-content">Content</label>
      <textarea
        id="memory-content"
        bind:value={editContent}
        rows="8"
        placeholder="Durable facts the agent should know across conversations…"
      ></textarea>

      <div class="editor-actions">
        <button class="btn-cancel" onclick={() => ((editing = null), (isNew = false))}>
          Cancel
        </button>
        <button
          class="btn-save"
          onclick={save}
          disabled={!editTitle.trim() || draftWorkspace !== workspacePath}
        >Save</button>
      </div>
    </div>
  {/if}

  <div class="notes-list">
    {#if isLoading && notes.length === 0}
      <div class="empty-hint" role="status">Loading workspace memory…</div>
    {:else if loadError}
      <div class="empty-hint">Memory notes are unavailable until the connection recovers.</div>
    {:else if notes.length === 0 && !isNew && !editing}
      <div class="empty-hint">
        No notes yet. Memory notes are injected into every agent run for this
        workspace — record conventions, decisions and gotchas once.
      </div>
    {:else}
      {#each notes as note (note.id)}
        <div class="note-card" class:active={editing?.id === note.id}>
          <div class="note-head">
            <span class="note-title">{note.title}</span>
            <span class="note-date">{formatDate(note.updated_at)}</span>
          </div>
          {#if note.tags}
            <div class="note-tags">
              {#each note.tags.split(',').map((t) => t.trim()).filter(Boolean) as tag}
                <span class="tag">{tag}</span>
              {/each}
            </div>
          {/if}
          <p class="note-preview">{note.content}</p>
          <div class="note-actions">
            <button class="btn-edit" onclick={() => startEdit(note)}>Edit</button>
            <button class="btn-del" onclick={() => remove(note)}>Delete</button>
          </div>
        </div>
      {/each}
    {/if}
  </div>
</div>

<style>
  .memory-panel {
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

  .load-error {
    padding: 6px 12px;
    color: var(--red);
    font-size: 11.5px;
    border-bottom: 1px solid var(--border-subtle);
    overflow-wrap: anywhere;
  }

  .editor-card {
    padding: 12px;
    background: var(--bg-panel);
    border-bottom: 1px solid var(--border-subtle);
    display: flex;
    flex-direction: column;
    gap: 4px;
  }

  .field-label {
    font-size: 11px;
    color: var(--text-muted);
    margin-top: 4px;
  }

  .editor-card input,
  .editor-card textarea {
    padding: 4px 8px;
    font-size: 12px;
  }

  .editor-card textarea {
    font-family: var(--font-mono);
    font-size: 11.5px;
    resize: vertical;
    min-height: 120px;
  }

  .editor-actions {
    display: flex;
    justify-content: flex-end;
    gap: 6px;
    margin-top: 6px;
  }

  .btn-cancel {
    padding: 4px 10px;
    border-radius: 4px;
    font-size: 11px;
    color: var(--text-muted);
  }

  .btn-save {
    padding: 4px 12px;
    background: var(--green);
    color: white;
    border-radius: 4px;
    font-size: 11px;
    font-weight: 600;
  }

  .btn-save:disabled {
    opacity: 0.5;
    cursor: default;
  }

  .notes-list {
    flex: 1;
    overflow-y: auto;
    padding: 8px;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .empty-hint {
    font-size: 12px;
    color: var(--text-faint);
    padding: 12px 8px;
    line-height: 1.5;
  }

  .note-card {
    padding: 8px 10px;
    background: var(--bg-panel);
    border: 1px solid var(--border-subtle);
    border-radius: 6px;
  }

  .note-card.active {
    border-color: var(--accent);
  }

  .note-head {
    display: flex;
    justify-content: space-between;
    align-items: baseline;
    gap: 8px;
  }

  .note-title {
    font-weight: 600;
    font-size: 12.5px;
    color: var(--text-main);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .note-date {
    flex-shrink: 0;
    font-size: 10px;
    color: var(--text-faint);
  }

  .note-tags {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
    margin-top: 4px;
  }

  .tag {
    font-family: var(--font-mono);
    font-size: 10px;
    background: var(--bg-hover);
    padding: 1px 6px;
    border-radius: 3px;
    color: var(--text-muted);
  }

  .note-preview {
    margin: 6px 0 4px;
    font-size: 11.5px;
    color: var(--text-muted);
    line-height: 1.45;
    display: -webkit-box;
    line-clamp: 3;
    -webkit-line-clamp: 3;
    -webkit-box-orient: vertical;
    overflow: hidden;
    user-select: text;
  }

  .note-actions {
    display: flex;
    gap: 6px;
  }

  .btn-edit,
  .btn-del {
    padding: 2px 8px;
    border-radius: 4px;
    font-size: 10.5px;
    background: var(--bg-hover);
    color: var(--text-muted);
  }

  .btn-edit:hover {
    color: var(--text-main);
  }

  .btn-del:hover {
    color: var(--red);
  }
</style>
