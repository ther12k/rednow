<script lang="ts">
  import type { FileEntry } from '../lib/types';
  import FileTree from './FileTree.svelte';

  let {
    entries = [],
    selectedPath = '',
    onSelectFile,
  }: {
    entries: FileEntry[];
    selectedPath: string;
    onSelectFile: (path: string) => void;
  } = $props();

  let expanded = $state<Record<string, boolean>>({});

  function toggleDir(path: string, e: MouseEvent) {
    e.stopPropagation();
    expanded[path] = !expanded[path];
  }

  function getFileIcon(name: string, isDir: boolean, isExpanded: boolean): string {
    if (isDir) {
      return isExpanded ? '📂' : '📁';
    }
    const ext = name.split('.').pop()?.toLowerCase();
    switch (ext) {
      case 'ts':
      case 'js':
        return '⚡';
      case 'svelte':
        return '🔥';
      case 'rs':
        return '🦀';
      case 'json':
        return '⚙️';
      case 'md':
        return '📝';
      case 'css':
      case 'scss':
        return '🎨';
      case 'html':
        return '🌐';
      case 'toml':
        return '📦';
      default:
        return '📄';
    }
  }
</script>

<div class="file-tree">
  {#each entries as entry (entry.path)}
    <div class="tree-node">
      <!-- svelte-ignore a11y_click_events_have_key_events -->
      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <div
        class="node-row"
        class:selected={selectedPath === entry.path}
        class:is-dir={entry.is_dir}
        onclick={(e) => {
          if (entry.is_dir) {
            toggleDir(entry.path, e);
          } else {
            onSelectFile(entry.path);
          }
        }}
      >
        <span class="icon">{getFileIcon(entry.name, entry.is_dir, !!expanded[entry.path])}</span>
        <span class="name">{entry.name}</span>
      </div>

      {#if entry.is_dir && expanded[entry.path] && entry.children}
        <div class="children">
          <FileTree
            entries={entry.children}
            {selectedPath}
            {onSelectFile}
          />
        </div>
      {/if}
    </div>
  {/each}
</div>

<style>
  .file-tree {
    display: flex;
    flex-direction: column;
    width: 100%;
  }

  .node-row {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 3px 8px;
    border-radius: 4px;
    cursor: pointer;
    font-size: 12.5px;
    color: var(--text-muted);
    transition: background 0.15s, color 0.15s;
    user-select: none;
  }

  .node-row:hover {
    background: var(--bg-hover);
    color: var(--text-main);
  }

  .node-row.selected {
    background: var(--accent-faint);
    color: var(--text-main);
    font-weight: 500;
  }

  .icon {
    font-size: 13px;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 16px;
  }

  .name {
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .children {
    padding-left: 14px;
    border-left: 1px solid var(--border-subtle);
    margin-left: 8px;
  }
</style>
