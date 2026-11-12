<script lang="ts">
  import type { PaletteCommand } from '../lib/types';

  let {
    open = false,
    commands = [],
    onclose,
  }: {
    open: boolean;
    commands: PaletteCommand[];
    onclose: () => void;
  } = $props();

  let query = $state('');
  let selectedIndex = $state(0);
  let inputElement = $state<HTMLInputElement>();

  // Subsequence fuzzy match, ranked: earlier matches and shorter labels win
  const filtered = $derived.by(() => {
    const q = query.trim().toLowerCase();
    if (!q) return commands.map((c) => ({ cmd: c, score: 0 }));
    const scored: { cmd: PaletteCommand; score: number }[] = [];
    for (const c of commands) {
      const hay = `${c.label} ${c.hint || ''} ${c.keywords || ''}`.toLowerCase();
      let hi = 0;
      let score = 0;
      let matched = true;
      for (const ch of q) {
        const idx = hay.indexOf(ch, hi);
        if (idx === -1) {
          matched = false;
          break;
        }
        score += idx === hi ? 0 : idx; // consecutive chars score better
        hi = idx + 1;
      }
      if (matched) scored.push({ cmd: c, score: score + hay.length });
    }
    return scored.sort((a, b) => a.score - b.score);
  });

  $effect(() => {
    // Reset and focus whenever the palette opens
    if (open) {
      query = '';
      selectedIndex = 0;
      setTimeout(() => inputElement?.focus(), 0);
    }
  });

  $effect(() => {
    // Keep selection inside the filtered list as the query changes
    if (selectedIndex >= filtered.length) selectedIndex = 0;
  });

  function run(c: PaletteCommand) {
    onclose();
    c.action();
  }

  function handleKeydown(e: KeyboardEvent) {
    if (e.key === 'Escape') {
      e.preventDefault();
      onclose();
    } else if (e.key === 'ArrowDown') {
      e.preventDefault();
      selectedIndex = Math.min(selectedIndex + 1, filtered.length - 1);
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      selectedIndex = Math.max(selectedIndex - 1, 0);
    } else if (e.key === 'Enter') {
      e.preventDefault();
      const item = filtered[selectedIndex];
      if (item) run(item.cmd);
    }
  }
</script>

{#if open}
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <div class="palette-backdrop" onclick={onclose}>
    <!-- svelte-ignore a11y_click_events_have_key_events -->
    <!-- svelte-ignore a11y_no_static_element_interactions -->
    <div
      class="palette"
      role="dialog"
      aria-modal="true"
      aria-label="Command palette"
      tabindex="-1"
      onclick={(e) => e.stopPropagation()}
    >
      <input
        bind:this={inputElement}
        bind:value={query}
        class="palette-input"
        type="text"
        placeholder="Type a command…"
        aria-label="Search commands"
        role="combobox"
        aria-expanded="true"
        aria-controls="command-palette-list"
        aria-activedescendant={filtered.length > 0 ? `palette-option-${selectedIndex}` : undefined}
        onkeydown={handleKeydown}
      />

      <div class="palette-list" id="command-palette-list" role="listbox" aria-label="Commands">
        {#if filtered.length === 0}
          <div class="palette-empty">No matching commands</div>
        {:else}
          {#each filtered as { cmd }, i}
            <!-- svelte-ignore a11y_click_events_have_key_events -->
            <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
            <div
              class="palette-item"
              class:selected={i === selectedIndex}
              role="option"
              id={`palette-option-${i}`}
              aria-selected={i === selectedIndex}
              tabindex="-1"
              onclick={() => run(cmd)}
              onmousemove={() => (selectedIndex = i)}
            >
              <span class="item-label">{cmd.label}</span>
              {#if cmd.hint}
                <span class="item-hint">{cmd.hint}</span>
              {/if}
            </div>
          {/each}
        {/if}
      </div>

      <div class="palette-footer">
        <span><kbd>↑↓</kbd> navigate</span>
        <span><kbd>↵</kbd> run</span>
        <span><kbd>esc</kbd> close</span>
      </div>
    </div>
  </div>
{/if}

<style>
  .palette-backdrop {
    position: fixed;
    inset: 0;
    background: rgba(0, 0, 0, 0.5);
    z-index: 1000;
    display: flex;
    justify-content: center;
    align-items: flex-start;
    padding-top: 12vh;
  }

  .palette {
    width: 520px;
    max-width: 90vw;
    background: var(--bg-panel);
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-lg);
    box-shadow: var(--shadow-card), 0 16px 40px rgba(0, 0, 0, 0.5);
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  .palette-input {
    border: none;
    border-bottom: 1px solid var(--border-subtle);
    border-radius: 0;
    background: var(--bg-surface);
    padding: 12px 14px;
    font-size: 14px;
  }

  .palette-input:focus {
    border-bottom-color: var(--border-subtle);
  }

  .palette-list {
    max-height: 320px;
    overflow-y: auto;
    padding: 6px;
  }

  .palette-item {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 7px 10px;
    border-radius: var(--radius-sm);
    cursor: pointer;
    font-size: 12.5px;
    color: var(--text-secondary);
  }

  .palette-item.selected {
    background: var(--bg-active);
    color: var(--text-main);
  }

  .item-label {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .item-hint {
    flex-shrink: 0;
    font-size: 10.5px;
    color: var(--text-faint);
  }

  .palette-empty {
    padding: 16px;
    text-align: center;
    color: var(--text-faint);
    font-size: 12px;
  }

  .palette-footer {
    display: flex;
    gap: 12px;
    padding: 6px 12px;
    border-top: 1px solid var(--border-subtle);
    background: var(--bg-surface);
    font-size: 10.5px;
    color: var(--text-faint);
  }

  .palette-footer kbd {
    background: var(--bg-hover);
    border-radius: 3px;
    padding: 1px 4px;
    font-family: var(--font-mono);
    color: var(--text-muted);
  }
</style>
